use crate::color::{resolve_bg_with_palette, resolve_fg_with_palette};
use crate::organism_block::{self, Edge as BodyEdge};
use crate::search::SearchMatch;
use crate::terminal::{
    clamp_terminal_dimensions, CursorShape, DynamicColorPalette, ProjectionKey, SyntheticRowKey,
    TerminalCell, UnderlineStyle,
};
use crate::theme::Theme;
use crate::theme::ThemeExt as _;
use jterm_core::organism_live::LiveAttentionTicket;

use std::time::Instant;

use iced::advanced::input_method::{self, InputMethod};
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::text::{self, Text};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::mouse;
use iced::{
    border, Background, Border, Color, Element, Event, Length, Pixels, Point, Rectangle, Shadow,
    Size,
};

/// Same-frame native body identity. It contains no terminal text or policy.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OrganismBodyGeometry {
    pub block: crate::terminal::RawRowId,
    pub epoch: u64,
    pub projection: ProjectionKey,
    pub rect: organism_block::Rect,
    pub travel: organism_block::Rect,
}

pub(crate) struct OrganismBody {
    pub block: crate::terminal::RawRowId,
    pub epoch: u64,
    pub sprite: String,
    pub walking_sprite: String,
    pub status: String,
    pub explanation: String,
    pub life: &'static str,
    pub frame: u64,
    pub wander: Option<u64>,
    pub bottom: bool,
    pub tone: Option<jterm_core::organism::Tone>,
}

impl OrganismBody {
    pub(crate) fn from_presentation(
        block: crate::terminal::RawRowId,
        epoch: u64,
        presentation: crate::organism::LivePresentation,
        frame: u64,
    ) -> Self {
        Self {
            block,
            epoch,
            frame,
            status: presentation.status.into_owned(),
            explanation: presentation.explanation.into_owned(),
            life: presentation.life,
            sprite: presentation.sprite,
            walking_sprite: presentation.walking_sprite,
            tone: presentation.tone,
            wander: presentation.wander,
            bottom: presentation.bottom,
        }
    }
}

#[cfg(test)]
#[path = "native_companion_tests.rs"]
mod native_companion_contracts;

#[derive(Clone, Debug)]
pub(crate) struct OrganismBodyObservation {
    pub geometry: Option<OrganismBodyGeometry>,
    pub edge: BodyEdge,
    pub ticket: Option<LiveAttentionTicket>,
}

pub(crate) fn organism_tone_color(
    tone: Option<jterm_core::organism::Tone>,
    theme: &Theme,
) -> Color {
    use jterm_core::organism::Tone;
    match tone {
        Some(Tone::Error) => theme.ansi_color(1),
        Some(Tone::Success) => theme.ansi_color(2),
        Some(Tone::Warning) => theme.ansi_color(3),
        Some(Tone::Quiet) => theme.ansi_color(4),
        _ => Theme::rgb_to_color32(theme.tabbar.active_border),
    }
}

/// The status card shares the reference CSS state colors without changing the
/// shared reaction or motion policy. Values are logical paint-only opacities.
fn organism_card_opacity(tone: Option<jterm_core::organism::Tone>) -> (f32, f32) {
    use jterm_core::organism::Tone;
    match tone {
        Some(Tone::Quiet) => (0.70, 0.035),
        Some(Tone::Success) => (0.55, 0.08),
        Some(Tone::Error) => (0.70, 0.10),
        Some(Tone::Warning) => (0.62, 0.07),
        _ => (0.90, 0.07),
    }
}

fn organism_body_border_opacity(tone: Option<jterm_core::organism::Tone>) -> f32 {
    use jterm_core::organism::Tone;
    match tone {
        Some(Tone::Quiet) => 0.32,
        Some(Tone::Error) => 0.55,
        _ => 0.50,
    }
}

fn chrome_text<Renderer: text::Renderer<Font = iced::Font>>(
    renderer: &mut Renderer,
    content: &str,
    area: Rectangle,
    font: iced::Font,
    size: f32,
    color: Color,
    clip: Rectangle,
) {
    if area.width <= 0.0 || area.height <= 0.0 {
        return;
    }
    let Some(clip) = clip.intersection(&area) else {
        return;
    };
    renderer.fill_text(
        Text {
            content: content.to_owned(),
            bounds: area.size(),
            size: Pixels(size),
            line_height: text::LineHeight::Absolute(Pixels(area.height)),
            font,
            align_x: text::Alignment::Left,
            align_y: iced::alignment::Vertical::Center,
            shaping: glyph_shaping(content),
            wrapping: text::Wrapping::None,
        },
        Point::new(area.x, area.center_y()),
        color,
        clip,
    );
}

/// Native chrome always excludes the reserved scrollbar lane, even when Auto
/// hides the thumb. Paint and control hit targets must share this coordinate.
fn block_chrome_right(bounds: Rectangle, metrics: Metrics) -> f32 {
    bounds.x + bounds.width - metrics.padding - SCROLLBAR_WIDTH
}

fn native_header_action(
    button: MouseButton,
    x: f32,
    bounds: Rectangle,
    metrics: Metrics,
    shift: bool,
    ctrl: bool,
) -> Option<BlockMouseAction> {
    let right = block_chrome_right(bounds, metrics);
    match button {
        MouseButton::Right => Some(BlockMouseAction::Menu),
        MouseButton::Left if x >= right - 3.0 * metrics.cell_w => Some(BlockMouseAction::Collapse),
        MouseButton::Left if x >= right - 6.0 * metrics.cell_w => Some(BlockMouseAction::Menu),
        MouseButton::Left => block_mouse_action(button, true, true, shift, ctrl, 1),
        MouseButton::Middle => None,
    }
}

fn native_body_rect(rect: Rectangle) -> organism_block::Rect {
    organism_block::Rect {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
    }
}

/// Which mouse button a [`MouseInput`] refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

impl MouseButton {
    pub const fn slot(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Middle => 1,
            Self::Right => 2,
        }
    }
}

/// A completed-card press that belongs to Block Mode instead of the PTY or
/// native terminal text selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockMouseAction {
    /// Plain single press on the card's prompt/header row.
    Replace,
    /// Left press on the card's copy affordance.
    Copy,
    /// Shift+single press anywhere in the completed card.
    Range,
    /// Ctrl+Shift+single press anywhere in the completed card.
    Toggle,
    /// Right press anywhere in the completed card.
    Menu,
    Collapse,
}

/// A collapsed-output summary that completed a stable click gesture. The
/// application revalidates both identities against the session's current
/// projection before mutating its policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryActivation {
    pub key: SyntheticRowKey,
    pub projection_key: ProjectionKey,
}

/// A semantic mouse interaction over the terminal grid, in 0-indexed cell
/// coordinates. Emitted by [`TermWidget`] and handled by the application.
#[derive(Debug, Clone, Copy)]
pub enum MouseInput {
    Press {
        col: usize,
        row: usize,
        button: MouseButton,
        shift: bool,
        alt: bool,
        ctrl: bool,
        count: u32,
        /// Press landed on a finalized history-card row. This stays true for
        /// ordinary output text selection even when no Block action claimed it.
        finalized: bool,
        /// Press is over a real grid cell that may activate a host-side link.
        /// Every grid surface qualifies except a finalized command/header;
        /// padding, gutter, and scrollbar never do.
        link_eligible: bool,
        /// Press is over real application-owned grid cells: an active/live
        /// card row, or any real grid row in alternate/non-Block mode. Padding,
        /// scrollbar, pre-zone history, and finalized cards remain local.
        app_eligible: bool,
        /// Block action claimed at press time. `None` keeps the ordinary PTY /
        /// native text-selection pipeline, including double/triple click.
        block: Option<BlockMouseAction>,
        /// Stable finalized-zone identity from the exact row snapshot used to
        /// classify `block`. The app must never re-target a later neighbour
        /// merely because the viewport moved before update handled the press.
        block_zone_id: Option<u64>,
        /// A Ctrl+single-left link activation confirmed on release.
        link: bool,
        /// Immutable terminal projection revision used to classify `link`.
        /// The application revalidates it before opening so resize, scrolling,
        /// buffer swaps, and output cannot retarget a stale press.
        link_revision: u64,
        /// Window-local pointer position. Context menus freeze this at open
        /// time so later pointer movement cannot move the stable-target panel.
        x: f32,
        y: f32,
    },
    Drag {
        col: usize,
        row: usize,
        count: u32,
    },
    /// Application motion in cell (1003) or physical pixel (1016) coordinates.
    AppMotion {
        col: usize,
        row: usize,
    },
    Release {
        col: usize,
        row: usize,
        button: MouseButton,
    },
    Wheel {
        col: usize,
        row: usize,
        up: bool,
        alt: bool,
        ctrl: bool,
        shift: bool,
        /// Number of whole lines this event scrolls (≥1).
        lines: usize,
        /// Wheel is over real live/active grid cells (not padding, scrollbar,
        /// or finalized history) and is therefore eligible for app reporting.
        app_eligible: bool,
        /// Exact arrow-profile authority for an alternate-scroll wheel event.
        alternate_generation: Option<u64>,
    },
    /// Drag/jump the scrollbar to an absolute scrollback offset
    /// (0 = bottom/live view).
    ScrollTo {
        offset: usize,
    },
    /// Absolute row coordinate including its sub-row fraction on a canvas.
    ScrollToExact {
        offset: f64,
    },
}

/// A Kitty-graphics image to paint: a cached RGBA handle plus its grid-cell
/// placement (col/row origin, cell span) and source pixel dimensions.
#[derive(Clone)]
pub struct KittyRender {
    pub(crate) stream: Option<std::sync::Arc<crate::kitty_graphics::StreamPreroll>>,
    pub handle: iced::advanced::image::Handle,
    pub col: usize,
    pub row: usize,
    pub cols: usize,
    pub rows: usize,
    pub id: u32,
    pub px_w: u32,
    pub px_h: u32,
}

impl KittyRender {
    fn bounds(&self, left: f32, top: f32, cell: Size) -> Rectangle {
        // Let the renderer snap both edges after applying the display scale.
        // Rounding logical cells first would drift at fractional zoom. The
        // client still owns the placement span, including non-square pixels.
        Rectangle {
            x: left + self.col as f32 * cell.width,
            y: top,
            width: self.cols as f32 * cell.width,
            height: self.rows as f32 * cell.height,
        }
    }

    fn raster(&self, left: f32, top: f32, cell: Size) -> (iced::advanced::image::Image, Rectangle) {
        (
            iced::advanced::image::Image::new(self.handle.clone()).snap(true),
            self.bounds(left, top, cell),
        )
    }

    fn activate(&self, copy: bool) {
        if let iced::advanced::image::Handle::Rgba {
            width,
            height,
            pixels,
            ..
        } = &self.handle
        {
            use jterm_core::image_viewer::{copy_rgba, open_rgba};
            let action = if copy { copy_rgba } else { open_rgba };
            if let Err(error) = action(*width, *height, pixels.clone(), |data| data.as_ref()) {
                log::warn!("Terminal image action failed: {error}");
            }
        }
    }
}

/// Width of the scrollbar gutter on the right edge, in pixels.
pub const SCROLLBAR_WIDTH: f32 = 10.0;
/// Minimum thumb height so it stays grabbable with deep scrollback.
const SCROLLBAR_MIN_THUMB: f32 = 24.0;
/// Width of the block-outcome stripe at the widget's left edge, in pixels.
const BLOCK_STRIPE_WIDTH: f32 = 3.0;
/// Width of the stripe on the active edge of a block selection (full opacity too).
const BLOCK_STRIPE_SELECTED_WIDTH: f32 = 5.0;
/// Finished/live cards use the same horizontal inset as the normal
/// Anvil/Forge Block surface. Compact mode halves it without moving column 0:
/// the inset is paint-only and therefore never changes PTY geometry.
const BLOCK_CARD_INSET: f32 = 8.0;
const BLOCK_CARD_COMPACT_INSET: f32 = 4.0;
const BLOCK_CARD_RADIUS: f32 = 10.0;
const BLOCK_CARD_COMPACT_RADIUS: f32 = 6.0;
/// Match the other Block surfaces: adjacent real edges form a 4px seam
/// (2px compact), without inserting synthetic terminal rows.
const BLOCK_CARD_EDGE_GAP: f32 = 2.0;
const BLOCK_CARD_COMPACT_EDGE_GAP: f32 = 1.0;
/// Width of the reserved card gutter. Ties to the stripe widths above: it must
/// cover the widest stripe
/// (`BLOCK_STRIPE_SELECTED_WIDTH` = 5px, plus 1px slack) so a press anywhere
/// on the visible stripe selects the block, even when the configured left
/// padding is narrower than the stripe. It must also exceed the window's
/// `RESIZE_EDGE` grip (5px): on a pane flush with the window's left border the
/// grip overlay swallows presses in its band, so anything narrower would leave
/// the stripe unclickable there.
/// Layout-owned space to the left of column zero while Block Mode is enabled.
/// Paint and hit testing stay inside this reservation and never cover glyphs.
const BLOCK_GUTTER_WIDTH: f32 = 8.0;

/// Visual role of one card. This is intentionally renderer-owned: Frost keeps
/// a single terminal grid while Anvil/Forge use separate VTE widgets, but the
/// user-visible state and theme-relative treatment remain the same.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlockCardKind {
    #[default]
    Finished,
    Failed,
    Unknown,
    Background,
    Active,
}

/// Paint-only Chat silhouette. Keep open fragment edges square and clamp all
/// corners, including the tail, before passing tiny rectangles to the renderer.
fn chat_card_radius(
    role: crate::chat_mode::ChatRole,
    width: f32,
    height: f32,
    real_top: bool,
    real_bottom: bool,
) -> border::Radius {
    use crate::chat_mode::ChatRole;
    let command = role == ChatRole::Command;
    let composer = role == ChatRole::Composer;
    let limit = (width.min(height) * 0.5).max(0.0);
    let rounded = (if command || composer {
        18.0_f32
    } else {
        16.0_f32
    })
    .min(limit);
    let tail = 5.0_f32.min(limit);
    border::Radius {
        top_left: if !real_top {
            0.0
        } else if !command && !composer {
            tail
        } else {
            rounded
        },
        top_right: if real_top { rounded } else { 0.0 },
        bottom_left: if real_bottom { rounded } else { 0.0 },
        bottom_right: if real_bottom { rounded } else { 0.0 },
    }
}

/// Chat exposes only read-only context actions; Shift-drag remains text selection.
/// Blank cells the app reserves after a badge for the copy/menu affordances.
pub const BLOCK_ACTION_CELLS: usize = 6;

/// Copy and menu affordance rectangles at the right end of a card's first
/// row, and the right edge left for the badge. Shared by paint and hit-test.
fn block_action_geometry(
    text_right: f32,
    card_inset: f32,
    row_y: f32,
    cw: f32,
    ch: f32,
) -> (Rectangle, Rectangle, f32) {
    let icon = (ch - 2.0).max(8.0);
    let gap = (cw * 0.5).max(2.0);
    let right = text_right - card_inset - 4.0;
    let more = Rectangle {
        x: right - icon,
        y: row_y + (ch - icon) / 2.0,
        width: icon,
        height: icon,
    };
    let copy = Rectangle {
        x: more.x - gap - icon,
        ..more
    };
    (copy, more, copy.x - gap)
}

/// First-row amber bookmark indicator geometry. In card/docked modes this
/// occupies the dedicated block gutter; in Unified mode (`block_gutter = false`)
/// it sits as a crisp dot/notch directly on the left semantic rail without
/// colliding with column 0 whenever horizontal padding allows.
fn block_bookmark_notch_bounds(
    mode: crate::config::TerminalMode,
    bounds: Rectangle,
    row_y: f32,
    ox: f32,
    metrics: Metrics,
    block: &BlockPaintRow,
) -> Rectangle {
    let ch = metrics.cell_h;
    if mode != crate::config::TerminalMode::Unified {
        let size = ch
            .min((metrics.block_gutter_width() - 2.0).max(1.0))
            .clamp(1.0, 7.0);
        return Rectangle {
            x: bounds.x + 1.0,
            y: row_y + (ch - size) / 2.0,
            width: size,
            height: size,
        };
    }

    let rail_w = if block.card_selection_active {
        3.5
    } else if block.card_selected || block.card_kind == BlockCardKind::Active {
        3.0
    } else {
        2.5
    };
    let rail_x = (ox - rail_w - 2.0).max(bounds.x + 1.0);
    let rail_actual_w = rail_w.min((ox - rail_x).max(0.0));
    let margin = (ox - bounds.x).max(0.0);

    let (x, width, height) = if margin >= 6.0 {
        let width = (margin - 2.0).clamp(4.0, 6.0).min((ch - 2.0).max(3.0));
        let height = (ch * 0.42)
            .clamp(5.0, 7.0)
            .min((ch - 2.0).max(3.0))
            .max(width);
        let rail_center = rail_x + rail_actual_w * 0.5;
        let max_x = (ox - width - 1.0).max(bounds.x + 1.0);
        let x = (rail_center - width * 0.5).clamp(bounds.x + 1.0, max_x);
        (x, width, height)
    } else if margin >= 2.0 {
        let gap = if margin >= 3.5 { 0.5 } else { 0.0 };
        let width = (margin - gap).clamp(2.0, 5.0);
        let height = (ch * 0.52).clamp(6.0, 9.0).min((ch - 2.0).max(3.0));
        let x = (ox - width - gap).max(bounds.x);
        (x, width, height)
    } else {
        let width = 3.0;
        let height = (ch * 0.52).clamp(6.0, 9.0).min((ch - 2.0).max(3.0));
        (bounds.x, width, height)
    };

    Rectangle {
        x,
        y: row_y + (ch - height) / 2.0,
        width,
        height,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BlockActionVisual {
    background: Option<Color>,
    border_color: Color,
    border_width: f32,
    radius: f32,
    ink: Color,
}

/// Visual tokens for the inline Copy / Menu action buttons at the right edge of
/// a command row. In Unified mode they get a subtle rounded pill border at rest
/// and a theme-safe accent tint on hover with >= 4.5 contrast on dark & light
/// themes.
fn block_action_button_visual(
    unified: bool,
    hovered: bool,
    card_hot: bool,
    height: f32,
    fg: Color,
    bg: Color,
    accent: Color,
) -> BlockActionVisual {
    if !unified {
        return BlockActionVisual {
            background: hovered.then_some(Color { a: 0.12, ..fg }),
            border_color: Color::TRANSPARENT,
            border_width: 0.0,
            radius: 4.0,
            ink: Color {
                a: if hovered { 0.95 } else { 0.62 },
                ..fg
            },
        };
    }

    let radius = (height * 0.5).max(4.0);
    if hovered {
        let fill_alpha = 0.20;
        let composited = crate::blend(
            Color { a: 1.0, ..bg },
            Color { a: 1.0, ..accent },
            fill_alpha,
        );
        let tinted = crate::blend(Color { a: 1.0, ..fg }, Color { a: 1.0, ..accent }, 0.28);
        let ink_rgb = if tinted.relative_contrast(composited) >= 4.5 {
            tinted
        } else {
            Color { a: 1.0, ..fg }
        };
        BlockActionVisual {
            background: Some(Color {
                a: fill_alpha,
                ..accent
            }),
            border_color: Color { a: 0.68, ..accent },
            border_width: 1.0,
            radius,
            ink: Color { a: 0.98, ..ink_rgb },
        }
    } else {
        let fill_alpha = if card_hot { 0.085 } else { 0.05 };
        let border_alpha = if card_hot { 0.26 } else { 0.16 };
        let ink_alpha = if card_hot { 0.86 } else { 0.70 };
        BlockActionVisual {
            background: Some(Color {
                a: fill_alpha,
                ..fg
            }),
            border_color: Color {
                a: border_alpha,
                ..fg
            },
            border_width: 1.0,
            radius,
            ink: Color { a: ink_alpha, ..fg },
        }
    }
}

/// True when the pointer sits strictly inside the Unified left semantic rail
/// strip (`[bounds.x, grid_left)`) of a finalized, selectable command row —
/// strictly clear of column 0 text selection, collapsed summaries, alt screen,
/// and application mouse reporting.
#[allow(clippy::too_many_arguments)]
fn unified_left_rail_hit(
    mode: crate::config::TerminalMode,
    pos: Point,
    bounds: Rectangle,
    grid_left: f32,
    over_grid: bool,
    finalized: bool,
    collapsed_summary: bool,
    app_mouse_active: bool,
) -> bool {
    mode == crate::config::TerminalMode::Unified
        && over_grid
        && finalized
        && !collapsed_summary
        && !app_mouse_active
        && pos.x >= bounds.x
        && pos.x < grid_left
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct UnifiedZoneFrameVisual {
    rail_color: Color,
    rail_width: f32,
    rail_alpha: f32,
    top_hairline: Option<Color>,
    bottom_hairline: Option<Color>,
}

/// Visual tokens for Unified mode's full-bleed left rail and subtle top/bottom
/// accent hairlines on selected and hovered command zones.
fn unified_zone_frame_visual(
    segment: BlockCardSegment,
    hovered: bool,
    rail_hovered: bool,
    default_fg: Color,
    block_accent: Color,
    stripe: Color,
) -> UnifiedZoneFrameVisual {
    let selected = segment.selection_active || segment.selected;
    let rail_color = if selected || (rail_hovered && segment.kind != BlockCardKind::Failed) {
        block_accent
    } else {
        stripe
    };
    let base_w: f32 = if segment.selection_active {
        3.5
    } else if segment.selected || segment.kind == BlockCardKind::Active {
        3.0
    } else {
        2.5
    };
    let rail_width = if rail_hovered {
        (base_w + 1.0).min(4.0)
    } else {
        base_w
    };
    let rail_alpha = if segment.selection_active || segment.kind == BlockCardKind::Active {
        1.0
    } else if rail_hovered {
        0.96
    } else if segment.selected || segment.kind == BlockCardKind::Failed {
        0.9
    } else if hovered {
        0.84
    } else {
        0.66
    };
    let top_hairline = if segment.real_top {
        if segment.selection_active {
            Some(alpha(block_accent, 0.62))
        } else if segment.selected {
            Some(alpha(block_accent, 0.42))
        } else if rail_hovered && segment.kind != BlockCardKind::Active {
            Some(alpha(block_accent, 0.40))
        } else if hovered && segment.kind != BlockCardKind::Active && segment.start_row > 0 {
            Some(alpha(default_fg, 0.24))
        } else if segment.start_row > 0 && segment.kind == BlockCardKind::Failed {
            Some(alpha(stripe, 0.36))
        } else if segment.start_row > 0 {
            Some(alpha(default_fg, 0.14))
        } else {
            None
        }
    } else {
        None
    };
    let bottom_hairline = if segment.real_bottom {
        if segment.selection_active {
            Some(alpha(block_accent, 0.56))
        } else if segment.selected || (rail_hovered && segment.kind != BlockCardKind::Active) {
            Some(alpha(block_accent, 0.34))
        } else if hovered && segment.kind != BlockCardKind::Active {
            Some(alpha(default_fg, 0.18))
        } else {
            None
        }
    } else {
        None
    };
    UnifiedZoneFrameVisual {
        rail_color,
        rail_width,
        rail_alpha,
        top_hairline,
        bottom_hairline,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ScrollbarMarkerRect {
    bounds: Rectangle,
    radius: f32,
}

/// Geometry for failed (red) and bookmarked (amber) ticks along the scrollbar.
/// Standalone ticks span the inset track width with rounded caps so long
/// sessions stay scannable; coincident failure + bookmark ticks split cleanly
/// side-by-side (failure left, bookmark right) so neither conceals the other.
fn scrollbar_marker_rect(
    sb_x: f32,
    track_top: f32,
    track_h: f32,
    fraction: f32,
    is_bookmark: bool,
    coincident: bool,
) -> ScrollbarMarkerRect {
    let height: f32 = if is_bookmark { 3.5 } else { 3.0 };
    let span = (track_h - height).max(0.0);
    let y = track_top + fraction.clamp(0.0, 1.0) * span;
    let half = (SCROLLBAR_WIDTH * 0.5).max(2.0);
    let (x, width) = if coincident {
        if is_bookmark {
            (sb_x + half, (SCROLLBAR_WIDTH - half).max(2.0))
        } else {
            (sb_x, half)
        }
    } else {
        let inset = 1.0_f32.min((SCROLLBAR_WIDTH - 2.0).max(0.0) * 0.5);
        (sb_x + inset, (SCROLLBAR_WIDTH - inset * 2.0).max(2.0))
    };
    ScrollbarMarkerRect {
        bounds: Rectangle {
            x,
            y,
            width,
            height,
        },
        radius: (height * 0.5).min(1.5),
    }
}

fn chat_card_mouse_action(button: MouseButton, completed: bool) -> Option<BlockMouseAction> {
    (completed && button == MouseButton::Right).then_some(BlockMouseAction::Menu)
}

fn block_mouse_action(
    button: MouseButton,
    row_has_selectable_block: bool,
    row_is_header: bool,
    shift: bool,
    ctrl: bool,
    count: u32,
) -> Option<BlockMouseAction> {
    if !row_has_selectable_block {
        return None;
    }
    match button {
        MouseButton::Right => Some(BlockMouseAction::Menu),
        MouseButton::Left if count != 1 => None,
        MouseButton::Left if ctrl && shift => Some(BlockMouseAction::Toggle),
        MouseButton::Left if shift => Some(BlockMouseAction::Range),
        MouseButton::Left if row_is_header => Some(BlockMouseAction::Replace),
        MouseButton::Left | MouseButton::Middle => None,
    }
}

fn app_mouse_surface_eligible(
    over_grid_rows: bool,
    over_grid_columns: bool,
    full_grid: bool,
    row_app_eligible: bool,
) -> bool {
    over_grid_rows && over_grid_columns && (full_grid || row_app_eligible)
}

pub fn link_surface_eligible(
    over_real_grid: bool,
    finalized: bool,
    finalized_header: bool,
) -> bool {
    over_real_grid && !(finalized && finalized_header)
}

pub fn ctrl_link_eligible(
    button: MouseButton,
    count: u32,
    ctrl: bool,
    shift: bool,
    link_surface: bool,
) -> bool {
    link_surface && button == MouseButton::Left && count == 1 && ctrl && !shift
}

pub fn ctrl_hover_eligible(ctrl: bool, shift: bool, alt: bool) -> bool {
    ctrl && !shift && !alt
}

/// Block-mode chrome for one visible grid row, precomputed by the app the
/// same way the per-row `selection` spans are. `Default` (all off) rows cost
/// nothing to draw.
#[derive(Clone, Debug, Default)]
pub struct BlockPaintRow {
    /// Display-only inter-card whitespace; even middle-click must remain
    /// inert instead of turning a synthetic row into a paste/input target.
    pub host_spacer: bool,
    pub native_header: Option<BlockHeaderPaint>,
    pub organism_status: Option<(usize, usize)>,
    /// This row belongs to a finalized block and participates in card hit
    /// routing. Running/live-prompt chrome deliberately leaves this false so
    /// their presses remain ordinary terminal/application input.
    pub selectable: bool,
    /// Stable retained zone represented by this finalized row. Unlike
    /// `card_group`, this survives viewport re-layout and is safe for actions.
    pub zone_id: Option<u64>,
    /// This primary-buffer row belongs to the active/live card and may be
    /// reported to an application that enabled mouse mode.
    pub app_eligible: bool,
    /// End-exclusive column of the command/header hit span on this row.
    /// `0` means output body; `usize::MAX` means the full physical row.
    pub header_end_col: usize,
    /// First row of a user-bookmarked block. Drawn as a small amber notch in
    /// the gutter so bookmark state does not rely on badge space or color of
    /// the command outcome stripe.
    pub bookmarked: bool,
    /// Gutter stripe color for this row; `None` draws no stripe.
    pub stripe: Option<Color>,
    /// Draw the stripe wider and at full opacity (active selection edge).
    pub stripe_strong: bool,
    /// Viewport-local identity shared by every visible row of one card. This
    /// lets the renderer batch a card into one backdrop and one border rather
    /// than repainting a full rectangle once per terminal row.
    pub card_group: Option<usize>,
    pub card_kind: BlockCardKind,
    /// These name real terminal/card edges, not merely viewport clipping.
    /// A long card entering from above therefore gets no fake rounded top, and
    /// one leaving below gets no fake bottom edge.
    pub card_top: bool,
    pub card_bottom: bool,
    pub card_selected: bool,
    pub card_selection_active: bool,
    /// Legacy/fallback 1px prompt separator. Cards use their real top border;
    /// non-card rows may still opt into this line.
    pub separator: bool,
    /// Right-aligned first-row badge (text, color). Only set when the cells
    /// it covers are blank — the app checks before asking for it.
    pub badge: Option<(String, Color)>,
    /// Copy and menu affordances after the badge. Only set when the app has
    /// verified `BLOCK_ACTION_CELLS` more blank cells on this row.
    pub actions: bool,
    /// Host-owned collapse affordance. Summary rows never participate in
    /// links, terminal text selection, cursor placement, or app mouse mode.
    pub collapsed_summary: Option<CollapsedSummaryPaint>,
    /// Already bounded and sanitized finalized-output preview.
    pub output_preview: String,
}

#[derive(Clone, Debug)]
pub struct BlockHeaderPaint {
    pub label: String,
    pub status: &'static str,
    pub collapsed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CollapsedSummaryPaint {
    pub key: SyntheticRowKey,
    pub hidden_display_rows: usize,
}

/// One contiguous visible slice of a card. `real_top`/`real_bottom` survive
/// viewport clipping so geometry never invents a rounded edge in the middle of
/// a long command's output.
#[derive(Clone, Copy, Debug, PartialEq)]
struct BlockCardSegment {
    group: usize,
    start_row: usize,
    end_row: usize,
    kind: BlockCardKind,
    real_top: bool,
    real_bottom: bool,
    selected: bool,
    selection_active: bool,
    stripe: Option<Color>,
    stripe_strong: bool,
}

pub(crate) const MAX_APP_WHEEL_LINES: usize = 64;

fn alternate_wheel_generation(
    generation: Option<u64>,
    shift: bool,
    ctrl: bool,
    app_eligible: bool,
) -> Option<u64> {
    if shift || ctrl || !app_eligible {
        None
    } else {
        generation
    }
}

fn accumulated_app_wheel(accum: &mut f32, dy: f32) -> Option<(bool, usize)> {
    if !dy.is_finite() || dy == 0.0 {
        return None;
    }
    if !accum.is_finite() || (*accum != 0.0 && (dy > 0.0) != (*accum > 0.0)) {
        *accum = 0.0;
    }
    *accum += dy.clamp(-(MAX_APP_WHEEL_LINES as f32), MAX_APP_WHEEL_LINES as f32);
    let whole = accum.trunc();
    *accum -= whole;
    (whole != 0.0).then_some((whole > 0.0, whole.abs() as usize))
}

/// Collect visible cards in O(visible rows). The app has already mapped block
/// zones to rows; draw/hover code must never rescan scrollback or zone history.
fn block_card_segments(rows: &[BlockPaintRow]) -> Vec<BlockCardSegment> {
    let mut segments = Vec::with_capacity(rows.len().min(32));
    let mut start = 0usize;
    while start < rows.len() {
        let Some(group) = rows[start].card_group else {
            start += 1;
            continue;
        };
        let mut end = start + 1;
        while end < rows.len() && rows[end].card_group == Some(group) {
            end += 1;
        }
        let first = &rows[start];
        let last = &rows[end - 1];
        segments.push(BlockCardSegment {
            group,
            start_row: start,
            end_row: end,
            kind: first.card_kind,
            real_top: first.card_top,
            real_bottom: last.card_bottom,
            selected: first.card_selected,
            selection_active: first.card_selection_active,
            stripe: first.stripe,
            stripe_strong: first.stripe_strong,
        });
        start = end;
    }
    segments
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BlockCardGeometry {
    body: Rectangle,
    radius: border::Radius,
}

/// Paint-only card geometry. Terminal `Metrics`, column count and row count do
/// not depend on this function, which is the key invariant for a native iced
/// mapping of the multi-widget Anvil/Forge design.
fn block_card_geometry(
    bounds: Rectangle,
    content_right: f32,
    grid_origin_y: f32,
    cell_height: f32,
    segment: BlockCardSegment,
    compact: bool,
) -> BlockCardGeometry {
    let inset = if compact {
        BLOCK_CARD_COMPACT_INSET
    } else {
        BLOCK_CARD_INSET
    };
    let corner = if compact {
        BLOCK_CARD_COMPACT_RADIUS
    } else {
        BLOCK_CARD_RADIUS
    };
    let mut top = grid_origin_y + segment.start_row as f32 * cell_height;
    let mut bottom = grid_origin_y + segment.end_row as f32 * cell_height;
    // Bound edge insets for tiny rows, as Ember does, so density cannot
    // invert a short card or move its top beyond the original row span.
    let gap = (if compact {
        BLOCK_CARD_COMPACT_EDGE_GAP
    } else {
        BLOCK_CARD_EDGE_GAP
    })
    .min(((bottom - top) * 0.25).max(0.0));
    if segment.real_top {
        top += gap;
    }
    if segment.real_bottom {
        bottom -= gap;
    }
    bottom = bottom.max(top);
    let left = bounds.x + inset;
    let right = (content_right - inset).max(left);
    let body = Rectangle {
        x: left,
        y: top,
        // Keep the global history scrollbar outside every card, like the
        // Anvil/Forge outer block scroller. `content_right` is its track's
        // left edge, already accounting for configured terminal padding.
        width: right - left,
        height: bottom - top,
    };
    BlockCardGeometry {
        body,
        radius: border::Radius {
            top_left: if segment.real_top { corner } else { 0.0 },
            top_right: if segment.real_top { corner } else { 0.0 },
            bottom_right: if segment.real_bottom { corner } else { 0.0 },
            bottom_left: if segment.real_bottom { corner } else { 0.0 },
        },
    }
}

fn block_card_stripe_bounds(
    widget_bounds: Rectangle,
    body: Rectangle,
    requested_width: f32,
    glyph_origin_x: f32,
) -> Rectangle {
    // The window resize overlay owns the outermost 5px. Start at or inside its
    // inner edge; a strong stripe may overlap the card body, but always keeps
    // a visible/clickable portion inside the existing 8px Block gutter.
    const WINDOW_RESIZE_EDGE: f32 = 5.0;
    let x = (body.x - requested_width).max(widget_bounds.x + WINDOW_RESIZE_EDGE);
    let width = (glyph_origin_x - x).clamp(0.0, requested_width.max(0.0));
    Rectangle {
        x,
        y: body.y,
        width,
        height: body.height,
    }
}

fn block_card_hover_contains(
    widget_bounds: Rectangle,
    body: Rectangle,
    pointer_x: f32,
    pointer_y: f32,
) -> bool {
    let left = (body.x - BLOCK_GUTTER_WIDTH).max(widget_bounds.x);
    let right = body.x + body.width;
    pointer_x >= left
        && pointer_x < right
        && pointer_y >= body.y
        && pointer_y < body.y + body.height
}

/// Rectangular pieces for a viewport-clipped card outline. A regular iced
/// `Quad` always paints all four border edges, so using it for a long card
/// would manufacture a horizontal cap at the viewport clip. The continuing
/// sides are always present; only real semantic top/bottom edges get caps.
fn clipped_block_card_border_bounds(
    body: Rectangle,
    real_top: bool,
    real_bottom: bool,
    requested_width: f32,
) -> [Option<Rectangle>; 4] {
    let width = requested_width
        .max(0.0)
        .min(body.width * 0.5)
        .min(body.height * 0.5);
    if width <= 0.0 {
        return [None; 4];
    }
    let left = Rectangle { width, ..body };
    let right = Rectangle {
        x: body.x + body.width - width,
        width,
        ..body
    };
    let top = Rectangle {
        height: width,
        ..body
    };
    let bottom = Rectangle {
        y: body.y + body.height - width,
        height: width,
        ..body
    };
    [
        Some(left),
        Some(right),
        real_top.then_some(top),
        real_bottom.then_some(bottom),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BlockCardVisual {
    background: Color,
    border: Color,
    border_width: f32,
    shadow: Shadow,
}

fn alpha(color: Color, value: f32) -> Color {
    Color {
        a: color.a * value.clamp(0.0, 1.0),
        ..color
    }
}

/// Shared card-state treatment expressed using theme colors instead of fixed
/// swatches. Alpha values mirror the Anvil/Forge CSS contract.
fn block_card_visual(
    segment: BlockCardSegment,
    foreground: Color,
    accent: Color,
    hovered: bool,
    opacity: f32,
) -> BlockCardVisual {
    let stripe = segment.stripe.unwrap_or(accent);
    let (background, border, border_width) = if segment.selection_active {
        (alpha(accent, 0.14), alpha(accent, 0.92), 2.0)
    } else if segment.selected {
        (alpha(accent, 0.08), alpha(accent, 0.48), 1.0)
    } else if hovered {
        (alpha(foreground, 0.05), alpha(foreground, 0.16), 1.0)
    } else {
        match segment.kind {
            BlockCardKind::Failed => (alpha(stripe, 0.11), alpha(foreground, 0.08), 1.0),
            BlockCardKind::Background => (alpha(accent, 0.07), alpha(accent, 0.24), 1.0),
            BlockCardKind::Active => (alpha(accent, 0.035), alpha(accent, 0.32), 1.0),
            BlockCardKind::Finished => (Color::TRANSPARENT, Color::TRANSPARENT, 0.0),
            BlockCardKind::Unknown => (alpha(foreground, 0.03), alpha(foreground, 0.08), 1.0),
        }
    };
    // History, live and hover states stay flat. Only the focused selection
    // carries a soft accent glow so it reads as the active card.
    let shadow = if segment.selection_active {
        Shadow {
            color: alpha(accent, 0.38),
            offset: iced::Vector::ZERO,
            blur_radius: 14.0,
        }
    } else {
        Shadow::default()
    };
    BlockCardVisual {
        background: alpha(background, opacity),
        border,
        border_width,
        shadow,
    }
}

/// One role policy for both Chat paint passes: output stays on the canvas,
/// while command and composer remain distinct. Preserve selection and outcome
/// state instead of overwriting it with the same generic bubble decoration.
fn chat_card_visual(
    role: crate::chat_mode::ChatRole,
    segment: BlockCardSegment,
    foreground: Color,
    accent: Color,
    hovered: bool,
    opacity: f32,
) -> BlockCardVisual {
    use crate::chat_mode::ChatRole;
    if segment.selected
        || segment.selection_active
        || !matches!(role, ChatRole::Command | ChatRole::Composer)
    {
        return block_card_visual(segment, foreground, accent, hovered, opacity);
    }
    let command = role == ChatRole::Command;
    if role == ChatRole::Composer {
        return BlockCardVisual {
            // The terminal underlay owns the current palette and opacity.
            background: Color::TRANSPARENT,
            border: alpha(accent, 0.37),
            border_width: 1.0,
            shadow: Shadow::default(),
        };
    }
    BlockCardVisual {
        background: alpha(
            alpha(
                if command { accent } else { foreground },
                if command { 0.30 } else { 0.055 },
            ),
            opacity,
        ),
        border: alpha(accent, if command { 0.20 } else { 0.37 }),
        border_width: 1.0,
        shadow: Shadow::default(),
    }
}

fn block_card_shadow(segment: BlockCardSegment, shadow: Shadow) -> Shadow {
    if segment.real_top && segment.real_bottom {
        shadow
    } else {
        // A shadow around a viewport-clipped rectangle would reintroduce the
        // same false horizontal cap that selective borders avoid.
        Shadow::default()
    }
}

fn hovered_link_color() -> Color {
    Color::from_rgb8(100, 200, 255)
}

/// Per-widget interaction state retained across frames.
struct State {
    terminal_mode: Option<crate::config::TerminalMode>,
    mode_epoch: u64,
    dragging: bool,
    scrollbar_dragging: bool,
    scrollbar_grab_offset: f32,
    selection_scroll_frame: Option<Instant>,
    /// Ordinary presses published to the app layer, independently per button.
    /// Right/middle do not arm
    /// text dragging, but their release must still follow the press across a
    /// pane boundary so mouse-reporting applications never get stuck buttons.
    published_presses: [bool; 3],
    /// Block presses are complete one-shot gestures. Remember every consumed
    /// button so interleaved releases cannot leak to a mouse-reporting app.
    consumed_presses: [bool; 3],
    last_click: Option<(Instant, usize, usize)>,
    click_count: u32,
    /// Fractional wheel lines not yet consumed, so sub-line trackpad pixel
    /// deltas accumulate into whole-line scrolls instead of being lost.
    scroll_accum: f32,
    alternate_generation: Option<u64>,
    pointer_modifiers: Option<iced::keyboard::Modifiers>,
    wheel_alt: Option<bool>,
    summary_press: Option<SummaryPress>,
    header_drag_press: Option<(MouseInput, ProjectionKey)>,
    link_press: Option<(MouseInput, Option<crate::link::Link>)>,
    image_press: Option<(Point, iced::advanced::image::Id, bool)>,
    organism_pointer: organism_block::Pointer<OrganismBodyGeometry>,
    body_geometry: Option<OrganismBodyGeometry>,
    body_frame: u64,
    body_walking: bool,
}

#[derive(Clone, Debug)]
struct SummaryPress {
    key: SyntheticRowKey,
    projection_key: ProjectionKey,
    point: Point,
    dragged: bool,
}

fn link_dragged(press: MouseInput, current: Point) -> bool {
    let MouseInput::Press { x, y, .. } = press else {
        return true;
    };
    (current.x - x).hypot(current.y - y) > 4.0
}

fn stable_summary_activation(
    press: SummaryPress,
    current: Option<CollapsedSummaryPaint>,
    current_projection: Option<&ProjectionKey>,
) -> Option<SummaryActivation> {
    (!press.dragged
        && current_projection == Some(&press.projection_key)
        && current.is_some_and(|summary| summary.key == press.key))
    .then_some(SummaryActivation {
        key: press.key,
        projection_key: press.projection_key,
    })
}

impl Default for State {
    fn default() -> Self {
        Self {
            terminal_mode: None,
            mode_epoch: 0,
            dragging: false,
            scrollbar_dragging: false,
            scrollbar_grab_offset: 0.0,
            selection_scroll_frame: None,
            published_presses: [false; 3],
            consumed_presses: [false; 3],
            last_click: None,
            click_count: 0,
            scroll_accum: 0.0,
            alternate_generation: None,
            pointer_modifiers: None,
            wheel_alt: None,
            summary_press: None,
            header_drag_press: None,
            link_press: None,
            image_press: None,
            organism_pointer: organism_block::Pointer::default(),
            body_geometry: None,
            body_frame: 0,
            body_walking: false,
        }
    }
}

impl State {
    fn consume_spacer_press(&mut self, button: MouseButton, spacer: bool) -> bool {
        if !spacer {
            return false;
        }
        self.consumed_presses[button.slot()] = true;
        self.published_presses[button.slot()] = false;
        if button == MouseButton::Left {
            self.dragging = false;
            self.summary_press = None;
            self.last_click = None;
            self.click_count = 0;
        }
        true
    }

    fn sync_app_wheel_alt(&mut self, alt: Option<bool>) {
        if self.wheel_alt != alt {
            self.scroll_accum = 0.0;
            self.wheel_alt = alt;
        }
    }

    fn sync_alternate_generation(&mut self, generation: Option<u64>) {
        if self.alternate_generation != generation {
            self.scroll_accum = 0.0;
            self.alternate_generation = generation;
        }
    }

    /// Focus loss can swallow the release that ends a gesture. Retire every
    /// widget-local owner before handling later mouse events in a surviving tree.
    fn reset_on_unfocused(&mut self, event: &Event) -> bool {
        if !matches!(event, Event::Window(iced::window::Event::Unfocused)) {
            return false;
        }
        *self = Self::default();
        true
    }
}

fn owns_mouse_release(
    published_presses: &[bool; 3],
    dragging: bool,
    scrollbar_dragging: bool,
    button: MouseButton,
) -> bool {
    published_presses[button.slot()]
        || (button == MouseButton::Left && (dragging || scrollbar_dragging))
}

/// Max gap between presses (ms) for them to count as a multi-click.
const MULTI_CLICK_MS: u128 = 400;

/// Pixel metrics for the terminal grid.
#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub font_size: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub padding: f32,
    pub block_gutter: bool,
    /// `cell_w` is the primary font's real measured advance, so a run of
    /// primary-font narrow ASCII glyphs shaped together lands exactly on the
    /// grid. False with the heuristic width: glyphs must be emitted per cell.
    pub mono_advance_exact: bool,
}

impl Metrics {
    pub fn new(font_size: f32, line_spacing: f32, padding: f32, block_gutter: bool) -> Self {
        let cell_w = (font_size * 0.6).max(1.0);
        let cell_h = (font_size * 1.2 * line_spacing).max(1.0);
        Metrics {
            font_size,
            cell_w,
            cell_h,
            padding,
            block_gutter,
            mono_advance_exact: false,
        }
    }

    /// Metrics whose cell width is the primary font's measured advance
    /// (cosmic-text, the same shaper iced renders with), which enables
    /// run-batched glyph emission. Falls back to the heuristic width — and
    /// per-cell emission — whenever the font cannot be measured or is not
    /// uniformly monospaced across printable ASCII.
    pub fn with_font(
        font: iced::Font,
        font_size: f32,
        line_spacing: f32,
        padding: f32,
        block_gutter: bool,
    ) -> Self {
        let mut metrics = Self::new(font_size, line_spacing, padding, block_gutter);
        if let Some(advance) = measure_mono_ascii_advance(font, font_size) {
            metrics.cell_w = advance;
            metrics.mono_advance_exact = true;
        }
        metrics
    }

    fn block_gutter_width(&self) -> f32 {
        if self.block_gutter {
            BLOCK_GUTTER_WIDTH
        } else {
            0.0
        }
    }

    /// Compute (cols, rows) that fit into the given pixel area.
    pub fn grid_size(&self, width: f32, height: f32) -> (usize, usize) {
        let usable_w = (width - self.padding * 2.0 - self.block_gutter_width()).max(0.0);
        let usable_h = (height - self.padding * 2.0).max(0.0);
        let cols = (usable_w / self.cell_w).floor() as usize;
        let rows = (usable_h / self.cell_h).floor() as usize;
        clamp_terminal_dimensions(cols.max(1), rows.max(1))
    }
}

type MouseHandler<'a, Message> =
    Box<dyn Fn(MouseInput, Option<crate::pixel_mouse::CellOffset>) -> Message + 'a>;

/// A custom widget that renders a terminal grid snapshot using the advanced
/// renderer (quads for backgrounds/cursor, real text shaping for glyphs).
pub struct TermWidget<'a, Message> {
    shared_shell: bool,
    wallpaper: bool,
    canvas: crate::transcript_canvas::CanvasGeometry,
    canvas_position: Option<f64>,
    codex_wheel: Option<&'a crate::codex_wheel::Motion>,
    preview_hints: Vec<crate::codex_hints::Hint>,
    sandbox_child: Option<i32>,
    sandbox_projection: Option<&'a crate::terminal::ProjectedViewport>,
    canvas_animating: bool,
    canvas_app_mouse: bool,
    app_wheel_reporting: bool,
    alternate_generation: Option<u64>,
    on_canvas_scroll: Option<Box<dyn Fn(f64, bool) -> Message + 'a>>,
    on_canvas_pause: Option<Box<dyn Fn() -> Message + 'a>>,
    mode_epoch: u64,
    terminal_mode: crate::config::TerminalMode,
    grid: crate::terminal::RowView<'a>,
    native_projection: Option<&'a crate::terminal::ProjectedViewport>,
    cursor: (usize, usize),
    cursor_visible: bool,
    cursor_shape: CursorShape,
    focused: bool,
    theme: &'a Theme,
    dynamic_palette: Option<&'a DynamicColorPalette>,
    dynamic_fg: Option<(u8, u8, u8)>,
    dynamic_bg: Option<(u8, u8, u8)>,
    dynamic_cursor: Option<(u8, u8, u8)>,
    metrics: Metrics,
    mono: iced::Font,
    cjk_mono: Option<iced::Font>,
    symbol_mono: Option<iced::Font>,
    math_symbol: Option<iced::Font>,
    nerd_symbol: Option<iced::Font>,
    /// Per visible row: the inclusive (start_col, end_col) span to highlight,
    /// or `None` for rows with no selection. `end_col` may exceed the row width.
    selection: Vec<Option<(usize, usize)>>,
    scroll_offset: usize,
    scrollback_len: usize,
    /// Per visible row block chrome (stripes, separators, badges), aligned
    /// with the grid rows exactly like `selection`. Empty = no block mode.
    blocks: Vec<BlockPaintRow>,
    chat_rows: &'a [crate::chat_mode::ChatRow],
    chat_projection: Option<&'a crate::terminal::ProjectedViewport>,
    projection_available: bool,
    paint_retained_projection: bool,
    retained_inline_text: bool,
    on_chat_submit: Option<Box<dyn Fn() -> Message + 'a>>,
    organism_body: Option<OrganismBody>,
    organism_status: Option<crate::organism::LivePresentation>,
    organism_expanded: bool,
    on_organism_toggle: Option<Box<dyn Fn(bool) -> Message + 'a>>,
    organism_offer: Option<LiveAttentionTicket>,
    organism_exit: Option<LiveAttentionTicket>,
    on_organism: Option<Box<dyn Fn(OrganismBodyObservation) -> Message + 'a>>,
    /// Alternate screen and disabled Block Mode have no history-card split;
    /// every real grid cell is application-owned there.
    app_mouse_full_grid: bool,
    /// Paint-only density switch shared with Anvil/Forge. It changes card
    /// inset/radius but deliberately not [`Metrics`] or terminal dimensions.
    block_compact: bool,
    /// Scrollbar-track fractions (0 = buffer top) of failed blocks; each gets
    /// a small red marker on the track. Empty = no block mode / no failures.
    block_markers: Vec<f32>,
    /// Scrollbar positions of bookmarked blocks, painted amber beside failure
    /// markers so off-screen bookmarks remain visible and navigable.
    block_bookmark_markers: Vec<f32>,
    /// Search matches in visible-grid coordinates (line = grid row index).
    search_matches: Vec<SearchMatch>,
    /// Identity `(line, col_start)` of the active match, highlighted distinctly.
    current_match: Option<(usize, usize)>,
    shift: bool,
    alt: bool,
    ctrl: bool,
    on_mouse: Option<MouseHandler<'a, Message>>,
    cell_hover: bool,
    pixel_tracking: Option<jterm_engine::mouse::MouseTracking>,
    pixel_scale: Option<f64>,
    on_summary: Option<Box<dyn Fn(SummaryActivation) -> Message + 'a>>,
    projection_key: Option<ProjectionKey>,
    /// Detected clickable links in visible-grid coordinates (line = grid row).
    links: &'a [crate::link::Link],
    link_revision: u64,
    /// Kitty-graphics placements to paint over the grid.
    images: Vec<KittyRender>,
    /// When false (Auto), the scrollbar is only drawn while scrolled up; when
    /// true (Always), it is drawn whenever scrollback exists.
    scrollbar_always: bool,
    /// Active IME pre-edit (composition) text plus the byte range the IME marks
    /// as its cursor/selection. Supplied to the runtime each redraw so it can
    /// paint the over-the-spot composition overlay at the terminal cursor.
    preedit: Option<(String, Option<std::ops::Range<usize>>)>,
    /// Native Vim supplies its projected caret in window pixels. Some(None)
    /// means the caret is outside the clipped split; do not invent an anchor.
    native_ime_cursor: Option<Option<Rectangle>>,
    /// Current phase of the blink clock: when false, cells with the blink
    /// attribute hide their glyph (drawn as background only).
    blink_on: bool,
    /// Window background opacity (0.05..=1.0). Below 1.0 the widget's own
    /// default-background fill is skipped so the translucent app background
    /// shows through; non-default cell backgrounds stay opaque, like ember.
    opacity: f32,
}

impl<'a, Message> TermWidget<'a, Message> {
    pub(crate) fn shared_shell(mut self) -> Self {
        self.shared_shell = true;
        self
    }

    pub(crate) fn wallpaper(mut self, visible: bool) -> Self {
        self.wallpaper = visible;
        self
    }

    /// Frozen annotation owner must be the same viewport as `grid`.
    pub(crate) fn native_projection(
        mut self,
        viewport: &'a crate::terminal::ProjectedViewport,
    ) -> Self {
        self.grid = viewport.row_view();
        self.native_projection = viewport.has_native_clusters().then_some(viewport);
        self
    }

    /// A rejected projection must not expose old geometry or emit coordinate input.
    pub fn projection_available(mut self, available: bool) -> Self {
        self.projection_available = available;
        self
    }

    /// Reuse the published cells while live coordinates are temporarily stale.
    pub fn paint_retained_projection(mut self, retained: bool) -> Self {
        self.paint_retained_projection = retained;
        self
    }

    pub fn retained_inline_text(mut self, enabled: bool) -> Self {
        self.retained_inline_text = enabled;
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        grid: impl Into<crate::terminal::RowView<'a>>,
        cursor: (usize, usize),
        cursor_visible: bool,
        cursor_shape: CursorShape,
        focused: bool,
        theme: &'a Theme,
        metrics: Metrics,
        mono: iced::Font,
        cjk_mono: Option<iced::Font>,
        symbol_mono: Option<iced::Font>,
        math_symbol: Option<iced::Font>,
        nerd_symbol: Option<iced::Font>,
        selection: Vec<Option<(usize, usize)>>,
        scroll_offset: usize,
        scrollback_len: usize,
    ) -> Self {
        TermWidget {
            canvas: crate::transcript_canvas::CanvasGeometry::default(),
            canvas_position: None,
            codex_wheel: None,
            preview_hints: Vec::new(),
            sandbox_child: None,
            sandbox_projection: None,
            canvas_animating: false,
            canvas_app_mouse: false,
            app_wheel_reporting: false,
            alternate_generation: None,
            on_canvas_scroll: None,
            on_canvas_pause: None,
            shared_shell: false,
            wallpaper: false,
            mode_epoch: 0,
            terminal_mode: crate::config::TerminalMode::Normal,
            grid: grid.into(),
            native_projection: None,
            cursor,
            cursor_visible,
            cursor_shape,
            focused,
            theme,
            dynamic_palette: None,
            dynamic_fg: None,
            dynamic_bg: None,
            dynamic_cursor: None,
            metrics,
            mono,
            cjk_mono,
            symbol_mono,
            math_symbol,
            nerd_symbol,
            selection,
            scroll_offset,
            scrollback_len,
            blocks: Vec::new(),
            chat_rows: &[],
            chat_projection: None,
            projection_available: true,
            paint_retained_projection: false,
            retained_inline_text: false,
            on_chat_submit: None,
            organism_body: None,
            organism_status: None,
            organism_expanded: false,
            on_organism_toggle: None,
            organism_offer: None,
            organism_exit: None,
            on_organism: None,
            app_mouse_full_grid: false,
            block_compact: false,
            block_markers: Vec::new(),
            block_bookmark_markers: Vec::new(),
            search_matches: Vec::new(),
            current_match: None,
            shift: false,
            alt: false,
            ctrl: false,
            on_mouse: None,
            cell_hover: false,
            pixel_tracking: None,
            pixel_scale: None,
            on_summary: None,
            projection_key: None,
            links: &[],
            link_revision: 0,
            images: Vec::new(),
            scrollbar_always: true,
            preedit: None,
            native_ime_cursor: None,
            blink_on: true,
            opacity: 1.0,
        }
    }

    pub(crate) fn set_native_ime_cursor(&mut self, cursor: Option<Rectangle>) {
        self.native_ime_cursor = Some(cursor);
    }

    /// Retire local state even when a mode changes away and back in one batch.
    pub(crate) fn interaction_mode(
        mut self,
        mode: crate::config::TerminalMode,
        epoch: u64,
    ) -> Self {
        self.terminal_mode = mode;
        self.mode_epoch = epoch;
        self
    }

    /// Set the window background opacity applied to the widget's default
    /// background fill.
    pub fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    /// Set the blink clock phase (true = glyphs visible).
    pub fn blink_on(mut self, on: bool) -> Self {
        self.blink_on = on;
        self
    }

    /// Supply the active IME pre-edit so the runtime can render the composition
    /// overlay and keep the input method enabled while this pane is focused.
    pub fn preedit(mut self, preedit: Option<(String, Option<std::ops::Range<usize>>)>) -> Self {
        self.preedit = preedit;
        self
    }

    /// Set scrollbar visibility: `true` = always shown, `false` = auto (only
    /// while scrolled up).
    pub fn scrollbar_always(mut self, always: bool) -> Self {
        self.scrollbar_always = always;
        self
    }

    /// Supply detected links to color, underline, and make clickable.
    pub fn links(mut self, links: &'a [crate::link::Link], revision: u64) -> Self {
        self.links = links;
        self.link_revision = revision;
        self
    }

    fn ctrl_hover_active(&self) -> bool {
        ctrl_hover_eligible(self.ctrl, self.shift, self.alt)
    }

    pub fn dynamic_palette(mut self, palette: &'a DynamicColorPalette) -> Self {
        self.dynamic_palette = Some(palette);
        self
    }

    /// Supply OSC 10/11/12 overrides for the default foreground, background,
    /// and cursor colors.
    pub fn dynamic_defaults(
        mut self,
        foreground: Option<(u8, u8, u8)>,
        background: Option<(u8, u8, u8)>,
        cursor: Option<(u8, u8, u8)>,
    ) -> Self {
        self.dynamic_fg = foreground;
        self.dynamic_bg = background;
        self.dynamic_cursor = cursor;
        self
    }

    /// Supply Kitty-graphics placements to paint over the grid.
    pub fn images(mut self, images: Vec<KittyRender>) -> Self {
        self.images = images;
        self
    }

    // Resolve against published textures, including a scrolled or clipped
    // placement. A Kitty protocol ID can be reused for different pixels.
    fn image_at(
        &self,
        point: Point,
        bounds: Rectangle,
        viewport: &Rectangle,
    ) -> Option<&KittyRender> {
        if self.images.is_empty()
            || (self.ctrl && self.link_at_position(point, bounds).is_some())
            || self.shift
            || self.alt
            || !viewport.contains(point)
            || !self.canvas_content_bounds(bounds).contains(point)
            || self
                .scrollbar_geometry(bounds)
                .is_some_and(|(_, _, x, _, _)| point.x >= x)
        {
            return None;
        }
        let left = bounds.x + self.metrics.padding + self.metrics.block_gutter_width();
        let cell = Size::new(self.metrics.cell_w, self.metrics.cell_h);
        self.images.iter().rev().find(|image| {
            let in_layer = !self.canvas.head
                || self.canvas.dock_start.is_none_or(|dock| {
                    (image.row >= dock) == (point.y >= self.row_y(bounds, dock))
                });
            in_layer
                && image
                    .bounds(left, self.row_y(bounds, image.row), cell)
                    .contains(point)
        })
    }

    /// Find the link covering a given (col, row) cell, if any.
    fn link_at(&self, col: usize, row: usize) -> Option<&crate::link::Link> {
        self.links.iter().find(|l| {
            l.line == row
                && col >= l.col_start
                && col < l.col_end
                && match l.link_type {
                    crate::link::LinkType::Url => crate::link::is_openable_url(&l.text),
                    crate::link::LinkType::FilePath | crate::link::LinkType::IpAddress => true,
                }
        })
    }

    /// Resolve pointer hover through the same real-grid and Block Mode surface
    /// rules used by press handling, so the hand cursor/highlight never
    /// promises an activation the application will refuse.
    fn link_at_position(&self, position: Point, bounds: Rectangle) -> Option<&crate::link::Link> {
        let (col, row) = self.link_cell_at_position(position, bounds)?;
        self.link_at(col, row)
    }

    fn over_real_grid(&self, position: Point, bounds: Rectangle) -> bool {
        let before_scrollbar = self
            .scrollbar_geometry(bounds)
            .is_none_or(|(_, _, scrollbar_x, _, _)| position.x < scrollbar_x);
        let grid_top = bounds.y + self.metrics.padding;
        let grid_bottom = grid_top
            + self
                .grid
                .len()
                .saturating_sub(usize::from(self.canvas.head)) as f32
                * self.metrics.cell_h;
        let grid_left = bounds.x + self.metrics.padding + self.metrics.block_gutter_width();
        let grid_width = self
            .grid
            .first()
            .map_or(0.0, |cells| cells.len() as f32 * self.metrics.cell_w);
        before_scrollbar
            && position.y >= grid_top
            && position.y < grid_bottom
            && position.x >= grid_left
            && position.x < grid_left + grid_width
    }

    fn link_cell_at_position(&self, position: Point, bounds: Rectangle) -> Option<(usize, usize)> {
        if !self.projection_available {
            return None;
        }
        let (col, row) = self.cell_at(position, bounds);
        let over_real_grid = self.over_real_grid(position, bounds);
        let block = self.blocks.get(row);
        let eligible = block
            .is_none_or(|block| !block.host_spacer && block.collapsed_summary.is_none())
            && link_surface_eligible(
                over_real_grid,
                block.is_some_and(|block| block.selectable),
                block.is_some_and(|block| col < block.header_end_col),
            );
        eligible.then_some((col, row))
    }

    /// Supply search matches (and the active match identity) to highlight.
    pub fn search(
        mut self,
        mut matches: Vec<SearchMatch>,
        current: Option<(usize, usize)>,
    ) -> Self {
        // The projected coordinates drive the paint sweep, independently
        // of the original hit order used by Find navigation.
        let position = |hit: &SearchMatch| (hit.line, hit.col_start);
        if !matches.is_sorted_by_key(position) {
            matches.sort_by_key(position);
        }
        self.search_matches = matches;
        self.current_match = current;
        self
    }

    /// Supply per-visible-row block chrome (empty disables block painting).
    pub fn blocks(mut self, blocks: Vec<BlockPaintRow>) -> Self {
        self.blocks = blocks;
        self
    }

    pub(crate) fn chat_rows(
        mut self,
        rows: &'a [crate::chat_mode::ChatRow],
        projection: Option<&'a crate::terminal::ProjectedViewport>,
        submit: Option<Message>,
    ) -> Self
    where
        Message: Clone + 'a,
    {
        self.chat_rows = rows;
        self.chat_projection = projection;
        self.on_chat_submit = submit.map(|message| Box::new(move || message.clone()) as _);
        // Dock paint/IME bounds also need this origin before history has an
        // overscan row. A taller composer can extend beyond the native child.
        self.canvas.dock_start = rows
            .iter()
            .position(|row| row.role == crate::chat_mode::ChatRole::Composer);
        self
    }

    fn card_geometry(&self, bounds: Rectangle, segment: BlockCardSegment) -> BlockCardGeometry {
        let oy = bounds.y
            + self.metrics.padding
            + self.canvas.offset(segment.start_row, self.metrics.cell_h);
        let right = block_chrome_right(bounds, self.metrics);
        let chat = self
            .chat_rows
            .get(segment.start_row)
            .filter(|_| self.terminal_mode == crate::config::TerminalMode::Chat);
        let Some(chat) = chat else {
            return block_card_geometry(
                bounds,
                right,
                oy,
                self.metrics.cell_h,
                segment,
                self.block_compact,
            );
        };
        let ox = bounds.x + self.metrics.padding + self.metrics.block_gutter_width();
        let left = (ox + chat.left_col as f32 * self.metrics.cell_w - 7.0).max(bounds.x + 2.0);
        // The full command width comes from the projection plan, so scrolling
        // a wrapped command out of view cannot make its capsule change width.
        let right = chat.command_cols.map_or(right, |columns| {
            (ox + (chat.left_col + columns) as f32 * self.metrics.cell_w + 7.0).min(right)
        });
        let top = self.row_y(bounds, segment.start_row);
        let bottom = top + (segment.end_row - segment.start_row) as f32 * self.metrics.cell_h;

        BlockCardGeometry {
            body: Rectangle {
                x: left,
                y: top,
                width: (right - left).max(0.0),
                height: bottom - top,
            },
            radius: chat_card_radius(
                chat.role,
                (right - left).max(0.0),
                bottom - top,
                segment.real_top,
                segment.real_bottom,
            ),
        }
    }

    /// This exact clipped rectangle is shared by paint, pointer cursor and
    /// activation. The footer is synthetic and can never own terminal input.
    fn chat_submit_geometry(&self, bounds: Rectangle, viewport: &Rectangle) -> Option<Rectangle> {
        if self.shared_shell || !self.focused || self.grid.first()?.len() < 8 {
            return None;
        }
        let row = self.chat_rows.iter().enumerate().find_map(|(row, chat)| {
            (chat.role == crate::chat_mode::ChatRole::Composer
                && chat.bottom
                && self.blocks.get(row).is_some_and(|block| block.host_spacer))
            .then_some(row)
        })?;
        let size = (self.metrics.cell_h - 2.0).max(1.0);
        Rectangle {
            x: block_chrome_right(bounds, self.metrics) - size - 7.0,
            y: self.row_y(bounds, row) + 1.0,
            width: size,
            height: size,
        }
        .intersection(&bounds)?
        .intersection(viewport)
    }

    fn chat_terminal_point_allowed(
        &self,
        pos: Point,
        bounds: Rectangle,
        viewport: &Rectangle,
    ) -> bool {
        let Some(projection) = self.chat_projection else {
            return true;
        };
        let left = bounds.x + self.metrics.padding + self.metrics.block_gutter_width();
        let top = bounds.y + self.metrics.padding;
        let right = (left + self.grid.first().map_or(0, <[_]>::len) as f32 * self.metrics.cell_w)
            .min(
                self.scrollbar_geometry(bounds)
                    .map_or(bounds.x + bounds.width, |(_, _, x, _, _)| x),
            );
        let bottom = top
            + self
                .grid
                .len()
                .saturating_sub(usize::from(self.canvas.head)) as f32
                * self.metrics.cell_h;
        if pos.x < left
            || pos.x >= right
            || pos.y < top
            || pos.y >= bottom
            || !bounds.contains(pos)
            || !viewport.contains(pos)
        {
            return false;
        }
        let (col, row) = self.cell_at(pos, bounds);
        crate::chat_mode::terminal_press_allowed(projection, projection.view_revision(), row, col)
    }

    pub(crate) fn organism_status(
        mut self,
        presentation: Option<crate::organism::LivePresentation>,
        expanded: bool,
        toggle: impl Fn(bool) -> Message + 'a,
    ) -> Self {
        self.organism_status = presentation;
        self.organism_expanded = expanded;
        self.on_organism_toggle = Some(Box::new(toggle));
        self
    }

    /// Paint/observe only. Native input routing and layout are untouched.
    pub(crate) fn organism_body(
        mut self,
        body: Option<OrganismBody>,
        offer: Option<LiveAttentionTicket>,
        exit: Option<LiveAttentionTicket>,
        callback: impl Fn(OrganismBodyObservation) -> Message + 'a,
    ) -> Self {
        self.organism_body = body;
        self.organism_offer = offer;
        self.organism_exit = exit;
        self.on_organism = Some(Box::new(callback));
        self
    }

    fn organism_geometry(
        &self,
        bounds: Rectangle,
        viewport: &Rectangle,
    ) -> Option<OrganismBodyGeometry> {
        let body = self.organism_body.as_ref()?;
        if !self.focused
            || self.app_mouse_full_grid
            || self.preedit.is_some()
            || !self.images.is_empty()
            || self.selection.iter().any(Option::is_some)
            || !organism_block::sprite_fits(&body.sprite)
            || !organism_block::sprite_fits(&body.walking_sprite)
        {
            return None;
        }
        let clip = self.canvas_content_bounds(bounds).intersection(viewport)?;
        let mut segment = block_card_segments(&self.blocks)
            .into_iter()
            .find(|segment| segment.kind == BlockCardKind::Active)?;
        // The Chat footer owns the submit affordance. The body can use only
        // the real, empty composer rows above it, even when wandering.
        if !self.chat_rows.is_empty() {
            while segment.end_row > segment.start_row
                && self.blocks.get(segment.end_row - 1)?.host_spacer
            {
                segment.end_row -= 1;
            }
        }
        let (cw, ch) = (self.metrics.cell_w, self.metrics.cell_h);
        let origin = (
            bounds.x + self.metrics.padding + self.metrics.block_gutter_width(),
            bounds.y + self.metrics.padding + self.canvas.offset(segment.start_row, ch),
        );
        let card = self.card_geometry(bounds, segment).body;
        // A clipped/incomplete card cannot contain the live body. Reject it
        // before examining blank cells, including during history scrolling.
        if !segment.real_top
            || !segment.real_bottom
            || !native_body_rect(clip).includes(native_body_rect(card))
            || self.cursor.0 < segment.start_row
            || self.cursor.0 >= segment.end_row
        {
            return None;
        }
        // Complete default cells only. Styled blanks, wide continuations, links,
        // badges and synthetic rows are occupied; no prompt/password guessing.
        // Only the suffix after the cursor can host the body. Start at its
        // bottom and stop at the first occupied row; preceding history cannot
        // change the verified blank-space envelope below that row.
        let mut last_occupied_row = None;
        let mut columns = usize::MAX;
        let suffix_start = self.cursor.0.checked_add(1)?;
        for row in (suffix_start..segment.end_row).rev() {
            let cells = self.grid.get(row)?;
            columns = columns.min(cells.len());
            let block = self.blocks.get(row)?;
            if cells.iter().any(|cell| *cell != TerminalCell::default())
                || block.badge.is_some()
                || block.collapsed_summary.is_some()
            {
                last_occupied_row = Some(row);
                break;
            }
        }
        let surface = organism_block::Surface {
            card: native_body_rect(card),
            clip: native_body_rect(clip),
            grid_origin: origin,
            cell: (cw, ch),
            start_row: segment.start_row,
            end_row: segment.end_row,
            cursor_row: self.cursor.0,
            last_occupied_row,
            columns,
            complete: segment.real_top && segment.real_bottom,
        };
        let (mut resting, travel) = organism_block::layout(surface)?;
        if body.bottom {
            resting.y = travel.y + travel.height - resting.height;
        }
        let rect = organism_block::wander(travel, resting, body.frame, body.wander, cw);
        Some(OrganismBodyGeometry {
            block: body.block,
            epoch: body.epoch,
            projection: self.projection_key.clone()?,
            rect,
            travel,
        })
    }

    fn painted_organism_geometry(
        &self,
        bounds: Rectangle,
        viewport: &Rectangle,
        previous: Option<&OrganismBodyGeometry>,
        previous_frame: u64,
        point: Option<(f32, f32)>,
    ) -> Option<OrganismBodyGeometry> {
        let mut current = self.organism_geometry(bounds, viewport)?;
        let body = self.organism_body.as_ref()?;
        if let Some(previous) = previous.filter(|old| {
            old.block == current.block
                && old.epoch == current.epoch
                && old.projection == current.projection
                && old.travel == current.travel
                && old.rect.y == current.rect.y
                && old.rect.width == current.rect.width
                && old.rect.height == current.rect.height
        }) {
            // Hold under the pointer regardless of greeting eligibility. On
            // release there is no catch-up jump: only one native cell per new
            // shared 100 ms epoch, never per arbitrary input/redraw event.
            if point.is_some_and(|point| previous.rect.contains(point))
                || body.frame == previous_frame
            {
                current.rect = previous.rect;
            } else if body.wander.is_some() {
                current.rect.x = previous.rect.x
                    + (current.rect.x - previous.rect.x)
                        .clamp(-self.metrics.cell_w, self.metrics.cell_w);
            }
        }
        Some(current)
    }

    /// Select the existing shared stride only for actual native movement. A
    /// geometry snap, hover freeze or reduced-motion placement is never a step.
    fn organism_walking(
        &self,
        current: Option<&OrganismBodyGeometry>,
        previous: &State,
        point: Option<(f32, f32)>,
    ) -> bool {
        let Some(body) = self.organism_body.as_ref() else {
            return false;
        };
        if body.wander.unwrap_or_default() == 0 {
            return false;
        }
        let Some((current, old)) = current.zip(previous.body_geometry.as_ref()) else {
            return false;
        };
        if current.block != old.block
            || current.epoch != old.epoch
            || current.projection != old.projection
            || current.travel != old.travel
            || current.rect.y != old.rect.y
            || current.rect.width != old.rect.width
            || current.rect.height != old.rect.height
            || point.is_some_and(|p| old.rect.contains(p) || current.rect.contains(p))
        {
            return false;
        }
        if body.frame == previous.body_frame {
            previous.body_walking
        } else {
            current.rect.x != old.rect.x
        }
    }

    /// Share the exact status-card and arrow rectangles between paint and hit
    /// testing. The retained line index also preserves a partly scrolled arrow.
    fn organism_status_geometry(
        &self,
        row_index: usize,
        bounds: Rectangle,
    ) -> Option<(Rectangle, Rectangle)> {
        let (line, rows) = self.blocks.get(row_index)?.organism_status?;
        if row_index > 0 && self.blocks[row_index - 1].organism_status.is_some() {
            return None;
        }
        let ch = self.metrics.cell_h;
        let cw = self.metrics.cell_w;
        let right = block_chrome_right(bounds, self.metrics);
        let area = Rectangle {
            x: bounds.x + 8.0,
            y: bounds.y
                + self.metrics.padding
                + (row_index as f32 - line as f32) * ch
                + self.canvas.offset(row_index, ch)
                + if rows == 1 { 1.0 } else { 3.0 },
            width: (right - bounds.x - 16.0).max(0.0),
            height: rows as f32 * ch - if rows == 1 { 2.0 } else { 6.0 },
        };
        if area.width < 160.0 || area.height <= 0.0 {
            return None;
        }
        let toggle = Rectangle {
            x: right - 3.0 * cw,
            y: area.y,
            width: 2.0 * cw,
            height: ch.min(area.height),
        };
        Some((area, toggle))
    }

    fn organism_speech_geometry(&self, body: &OrganismBodyGeometry) -> Option<Rectangle> {
        if !self.organism_expanded {
            return None;
        }
        let width = (body.rect.x - body.travel.x - 8.0).min(240.0);
        if width < 150.0 {
            return None;
        }
        let speech = organism_block::Rect {
            x: body.rect.x - width - 8.0,
            y: body.rect.y,
            width,
            height: 64.0,
        };
        body.travel.includes(speech).then_some(Rectangle {
            x: speech.x,
            y: speech.y,
            width,
            height: speech.height,
        })
    }

    fn organism_toggle_at(&self, position: Point, bounds: Rectangle, viewport: &Rectangle) -> bool {
        if !self.focused || self.organism_status.is_none() {
            return false;
        }
        let Some(clip) = bounds.intersection(viewport) else {
            return false;
        };
        self.blocks.iter().enumerate().any(|(row, _)| {
            self.organism_status_geometry(row, bounds)
                .and_then(|(_, toggle)| toggle.intersection(&clip))
                .is_some_and(|toggle| toggle.contains(position))
        })
    }

    pub(crate) fn alternate_scroll_generation(mut self, generation: Option<u64>) -> Self {
        self.alternate_generation = generation;
        self
    }

    pub(crate) fn application_wheel_reporting(mut self, reporting: bool) -> Self {
        self.app_wheel_reporting = reporting;
        self
    }

    pub fn app_mouse_full_grid(mut self, full_grid: bool) -> Self {
        self.app_mouse_full_grid = full_grid;
        self
    }

    pub fn block_compact(mut self, compact: bool) -> Self {
        self.block_compact = compact;
        self
    }

    /// Supply failed-block positions as fractions along the scrollbar track
    /// (block mode); empty draws no markers.
    pub fn block_markers(mut self, markers: Vec<f32>) -> Self {
        self.block_markers = markers;
        self
    }

    pub fn block_bookmark_markers(mut self, markers: Vec<f32>) -> Self {
        self.block_bookmark_markers = markers;
        self
    }

    /// Scrollbar track + thumb geometry, or `None` when there is nothing to
    /// scroll. Returns `(track_top, track_h, x, thumb_y, thumb_h)`.
    fn scrollbar_geometry(&self, bounds: Rectangle) -> Option<(f32, f32, f32, f32, f32)> {
        // Auto mode: only reveal the scrollbar while scrolled up into history.
        if !self.scrollbar_always
            && self.canvas_position.unwrap_or(self.scroll_offset as f64) == 0.0
        {
            return None;
        }
        self.scrollbar_track(bounds)
    }

    // Auto-hide affects paint and new presses. A captured drag can reach
    // the live edge and reverse direction without releasing the pointer.
    fn scrollbar_track(&self, bounds: Rectangle) -> Option<(f32, f32, f32, f32, f32)> {
        if self.scrollback_len == 0 {
            return None;
        }
        let pad = self.metrics.padding;
        let track_top = bounds.y + pad;
        // The docked input surface clips history at the original prompt row.
        // Keep both the thumb and its drag range inside that same clip.
        let dock = self.canvas.dock_start.filter(|_| {
            self.shared_shell && self.terminal_mode == crate::config::TerminalMode::Block
        });
        let rows = dock
            .unwrap_or(self.grid.len())
            .saturating_sub(usize::from(self.canvas.head));
        if rows == 0 {
            return None;
        }
        let total = self.scrollback_len + rows;
        let mut track_h = bounds.height - pad * 2.0;
        if let Some(row) = dock {
            track_h = track_h.min(self.row_y(bounds, row) - track_top);
        }
        let track_h = track_h.max(1.0);
        let x = bounds.x + bounds.width - pad - SCROLLBAR_WIDTH;
        let thumb_h = ((rows as f32 / total as f32) * track_h)
            .clamp(SCROLLBAR_MIN_THUMB.min(track_h), track_h);
        // offset == 0 → thumb at bottom (live view); offset == max → top.
        let frac = self.canvas_position.unwrap_or(self.scroll_offset as f64) as f32
            / self.scrollback_len as f32;
        let thumb_y = track_top + (track_h - thumb_h) * (1.0 - frac);
        Some((track_top, track_h, x, thumb_y, thumb_h))
    }

    /// Map a pointer y-coordinate to history while preserving its grab point.
    fn offset_from_y(&self, y: f32, bounds: Rectangle, grab_offset: f32) -> usize {
        self.exact_offset_from_y(y, bounds, grab_offset).round() as usize
    }

    fn exact_offset_from_y(&self, y: f32, bounds: Rectangle, grab_offset: f32) -> f64 {
        let Some((track_top, track_h, _, _, thumb_h)) = self.scrollbar_track(bounds) else {
            return 0.0;
        };
        let usable = (track_h - thumb_h).max(1.0);
        let rel = (y - track_top - grab_offset.clamp(0.0, thumb_h)).clamp(0.0, usable);
        let frac = 1.0 - rel / usable;
        f64::from(frac) * self.scrollback_len as f64
    }

    fn scrollbar_input(&self, y: f32, bounds: Rectangle, grab_offset: f32) -> MouseInput {
        if self.canvas_position.is_some() {
            MouseInput::ScrollToExact {
                offset: self.exact_offset_from_y(y, bounds, grab_offset),
            }
        } else {
            MouseInput::ScrollTo {
                offset: self.offset_from_y(y, bounds, grab_offset),
            }
        }
    }

    /// Register a callback that maps grid mouse interactions to messages.
    pub fn on_mouse(mut self, f: impl Fn(MouseInput) -> Message + 'a) -> Self {
        self.on_mouse = Some(Box::new(move |input, _| f(input)));
        self
    }

    pub(crate) fn on_mouse_with_offset(
        mut self,
        cell_hover: bool,
        pixel_tracking: Option<jterm_engine::mouse::MouseTracking>,
        pixel_scale: Option<f64>,
        f: impl Fn(MouseInput, Option<crate::pixel_mouse::CellOffset>) -> Message + 'a,
    ) -> Self {
        self.on_mouse = Some(Box::new(f));
        self.cell_hover = cell_hover;
        self.pixel_tracking = pixel_tracking;
        self.pixel_scale = pixel_scale;
        self
    }

    /// Register the stable release-time action for a collapsed-output summary.
    pub fn on_summary(
        mut self,
        projection_key: ProjectionKey,
        f: impl Fn(SummaryActivation) -> Message + 'a,
    ) -> Self {
        self.projection_key = Some(projection_key);
        self.on_summary = Some(Box::new(f));
        self
    }

    /// Supply the keyboard modifier state tracked by the application, used to
    /// distinguish selection (shift) and block-selection (alt) from app mouse
    /// reporting.
    pub fn modifiers(mut self, shift: bool, alt: bool, ctrl: bool) -> Self {
        self.set_event_modifiers(shift, alt, ctrl);
        self
    }

    pub(crate) fn set_event_modifiers(&mut self, shift: bool, alt: bool, ctrl: bool) {
        self.shift = shift;
        self.alt = alt;
        self.ctrl = ctrl;
    }

    /// Convert an absolute pixel position into a clamped 0-indexed (col, row).
    fn cell_at(&self, pos: Point, bounds: Rectangle) -> (usize, usize) {
        let pad = self.metrics.padding;
        let cw = self.metrics.cell_w.max(1.0);
        let ch = self.metrics.cell_h.max(1.0);
        let rel_x = (pos.x - bounds.x - pad - self.metrics.block_gutter_width()).max(0.0);
        let rel_y = (pos.y - bounds.y - pad).max(0.0);
        let max_row = self.grid.len().saturating_sub(1);
        let max_col = self
            .grid
            .first()
            .map(|r| r.len())
            .unwrap_or(1)
            .saturating_sub(1);
        let col = ((rel_x / cw) as usize).min(max_col);
        let row = self.canvas.row(rel_y, ch, max_row + 1);
        (col, row)
    }

    fn cell_offset(
        &self,
        pos: Point,
        bounds: Rectangle,
        col: usize,
        row: usize,
    ) -> Option<crate::pixel_mouse::CellOffset> {
        self.pixel_tracking?;
        let scale = self.pixel_scale?;
        let left = bounds.x + self.metrics.padding + self.metrics.block_gutter_width();
        let cell_width = f64::from(self.metrics.cell_w);
        let cell_height = f64::from(self.metrics.cell_h);
        // Keep the actual painted origin, but perform subtraction before any
        // division into cell fractions. The app may map this row to a live row.
        let x = f64::from(pos.x) - f64::from(left) - col as f64 * cell_width;
        let y = f64::from(pos.y) - f64::from(self.row_y(bounds, row));
        crate::pixel_mouse::CellOffset::from_logical(x, y, cell_width, cell_height, scale)
    }

    // ModifiersChanged and the mouse press may be in the same input batch,
    // before a new widget has been built with the updated modifiers.
    fn mouse_modifiers(&self, state: &State) -> (bool, bool, bool) {
        state
            .pointer_modifiers
            .map_or((self.shift, self.ctrl, self.alt), |mods| {
                (mods.shift(), mods.control(), mods.alt())
            })
    }

    fn retained_text_input(
        &self,
        state: &mut State,
        event: &Event,
        cursor: mouse::Cursor,
        bounds: Rectangle,
        viewport: &Rectangle,
    ) -> Option<MouseInput> {
        let left = MouseButton::Left.slot();
        let (shift, ctrl, alt) = self.mouse_modifiers(state);
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if !ctrl => {
                let pos = cursor.position_over(bounds.intersection(viewport)?)?;
                let grid_left = bounds.x + self.metrics.padding + self.metrics.block_gutter_width();
                let grid_top = bounds.y + self.metrics.padding;
                let grid_bottom = grid_top
                    + self
                        .grid
                        .len()
                        .saturating_sub(usize::from(self.canvas.head)) as f32
                        * self.metrics.cell_h;
                let grid_right = grid_left + self.grid.first()?.len() as f32 * self.metrics.cell_w;
                let edge = self
                    .scrollbar_geometry(bounds)
                    .map_or(grid_right, |(_, _, x, _, _)| x);
                if !(grid_left..grid_right.min(edge)).contains(&pos.x)
                    || !(grid_top..grid_bottom).contains(&pos.y)
                {
                    return None;
                }
                let (col, row) = self.cell_at(pos, bounds);
                state.dragging = true;
                state.published_presses[left] = true;
                Some(MouseInput::Press {
                    col,
                    row,
                    button: MouseButton::Left,
                    shift,
                    alt,
                    ctrl: false,
                    count: 1,
                    finalized: false,
                    link_eligible: false,
                    app_eligible: false,
                    block: None,
                    block_zone_id: None,
                    link: false,
                    link_revision: 0,
                    x: pos.x,
                    y: pos.y,
                })
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if state.dragging => {
                let (col, row) = self.cell_at(cursor.position()?, bounds);
                Some(MouseInput::Drag { col, row, count: 1 })
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if state.dragging => {
                state.dragging = false;
                state.published_presses[left] = false;
                let (col, row) = cursor
                    .position()
                    .map_or((0, usize::MAX), |pos| self.cell_at(pos, bounds));
                Some(MouseInput::Release {
                    col,
                    row,
                    button: MouseButton::Left,
                })
            }
            _ => None,
        }
    }

    pub(crate) fn transcript_canvas(
        mut self,
        canvas: &crate::transcript_canvas::TranscriptCanvas,
        head: bool,
        app_mouse: bool,
        scroll: impl Fn(f64, bool) -> Message + 'a,
        pause: impl Fn() -> Message + 'a,
    ) -> Self {
        if canvas.enabled() && head {
            self.canvas =
                crate::transcript_canvas::CanvasGeometry::for_view(canvas, head, self.chat_rows);
            self.canvas_position = Some(canvas.position_rows());
            self.canvas_animating = canvas.animating();
            self.canvas_app_mouse = app_mouse;
            self.on_canvas_scroll = Some(Box::new(scroll));
            self.on_canvas_pause = Some(Box::new(pause));
        }
        self
    }

    pub(crate) fn preview_hints(mut self, hints: Vec<crate::codex_hints::Hint>) -> Self {
        self.preview_hints = hints;
        self
    }

    pub(crate) fn sandbox_child(
        mut self,
        child: Option<i32>,
        projection: &'a crate::terminal::ProjectedViewport,
    ) -> Self {
        self.sandbox_child = child;
        self.sandbox_projection = child.map(|_| projection);
        self
    }

    pub(crate) fn codex_wheel(mut self, motion: Option<&'a crate::codex_wheel::Motion>) -> Self {
        self.codex_wheel = motion;
        self
    }

    fn row_y(&self, bounds: Rectangle, row: usize) -> f32 {
        self.canvas
            .y(bounds.y + self.metrics.padding, row, self.metrics.cell_h)
    }

    /// Overscan exists only inside the grid: its hidden tail must never leak
    /// into padding where pointer geometry intentionally has no terminal row.
    fn canvas_content_bounds(&self, bounds: Rectangle) -> Rectangle {
        if !self.canvas.head {
            return bounds;
        }
        let pad = self.metrics.padding;
        Rectangle {
            y: bounds.y + pad,
            height: (self.grid.len().saturating_sub(1) as f32 * self.metrics.cell_h)
                .min((bounds.height - pad * 2.0).max(0.0)),
            ..bounds
        }
    }

    /// The dock translates the same native grid into a smaller input clip.
    /// Its final row may extend through the canonical widget's bottom padding;
    /// enlarge only the presentation bound, keeping the grid and origin intact.
    fn prompt_presentation_bounds(&self, mut bounds: Rectangle, viewport: &Rectangle) -> Rectangle {
        if self.shared_shell
            && self.canvas.dock_start.is_some_and(|row| {
                let y = self.row_y(bounds, row);
                y >= viewport.y && y < viewport.y + viewport.height
            })
        {
            bounds.height = bounds.height.max(viewport.y + viewport.height - bounds.y);
        }
        bounds
    }
}

fn should_use_symbol_fallback_font(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2190..=0x21FF
            | 0x2200..=0x22FF
            | 0x2300..=0x23FF
            | 0x2500..=0x259F
            | 0x25A0..=0x25FF
            | 0x2600..=0x26FF
            | 0x2700..=0x27BF
            | 0x27C0..=0x27FF
            | 0x2800..=0x28FF
            | 0x2900..=0x2AFF
            | 0x2B00..=0x2BFF
    )
}

fn should_use_math_symbol_fallback_font(ch: char) -> bool {
    matches!(ch as u32, 0x1D400..=0x1D7FF)
}

fn should_use_nerd_symbol_fallback_font(ch: char) -> bool {
    matches!(ch as u32, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD)
}

fn should_use_cjk_fallback_font(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0x2EFF
            | 0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3100..=0x312F
            | 0x3130..=0x318F
            | 0x31A0..=0x31BF
            | 0x31C0..=0x31EF
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
    )
}

thread_local! {
    // Share the font database between metrics and grid font fallback
    // resolution. Scanning it again during each zoom would stall input.
    static METRICS_FONT_SYSTEM: std::cell::RefCell<Option<cosmic_text::FontSystem>> =
        const { std::cell::RefCell::new(None) };
}

fn with_metrics_font_system<T>(read: impl FnOnce(&mut cosmic_text::FontSystem) -> T) -> T {
    METRICS_FONT_SYSTEM.with(|slot| {
        let mut slot = slot.borrow_mut();
        read(slot.get_or_insert_with(cosmic_text::FontSystem::new))
    })
}

/// A missing named font may fall back to a proportional sans face in
/// cosmic-text. Merely placing those glyphs at fixed columns still lets wide
/// letters overlap. Resolve a real installed monospace family before both
/// measuring and painting; keep an explicitly available family unchanged.
pub(crate) fn resolve_grid_font(font: iced::Font) -> iced::Font {
    with_metrics_font_system(|system| {
        let db = system.db();
        if let iced::font::Family::Name(requested) = font.family {
            if let Some(name) = db
                .faces()
                .flat_map(|face| &face.families)
                .map(|(name, _)| name)
                .find(|name| name.eq_ignore_ascii_case(requested))
            {
                return iced::Font {
                    family: crate::font_for_family(name).family,
                    ..font
                };
            }
        } else if font.family != iced::font::Family::Monospace {
            return font;
        }
        let installed: Vec<_> = db
            .faces()
            .filter(|face| face.monospaced)
            .flat_map(|face| &face.families)
            .map(|(name, _)| name.as_str())
            .collect();
        let preferred = [
            "DejaVu Sans Mono",
            "Noto Sans Mono",
            "Liberation Mono",
            "Noto Sans Mono CJK SC",
        ];
        let family = preferred
            .iter()
            .find_map(|wanted| {
                installed
                    .iter()
                    .copied()
                    .find(|name| name.eq_ignore_ascii_case(wanted))
            })
            .or_else(|| installed.first().copied());
        if let Some(family) = family {
            iced::Font {
                family: crate::font_for_family(family).family,
                ..font
            }
        } else {
            font
        }
    })
}

/// Cache an installed CJK family with verified glyph coverage. Fontconfig's
/// monospace:lang query can return a Latin face whose slanted fallback has no
/// CJK glyphs. Choose real outlines before applying plugin font attributes.
fn native_editor_cjk_font() -> Option<(iced::font::Family, iced::font::Style)> {
    static CJK: std::sync::OnceLock<Option<(iced::font::Family, iced::font::Style)>> =
        std::sync::OnceLock::new();
    *CJK.get_or_init(|| {
        with_metrics_font_system(|system| {
            let preferred = [
                "Noto Sans Mono CJK SC",
                "Noto Sans CJK SC",
                "Noto Sans Mono CJK JP",
                "Noto Sans CJK JP",
            ];
            let mut faces: Vec<_> = system
                .db()
                .faces()
                .filter_map(|face| {
                    let name = face.families.first()?.0.clone();
                    let rank = preferred
                        .iter()
                        .position(|want| name.eq_ignore_ascii_case(want))
                        .unwrap_or(preferred.len());
                    Some((
                        rank,
                        face.weight.0.abs_diff(400),
                        face.id,
                        name,
                        face.style,
                        face.weight,
                    ))
                })
                .collect();
            faces.sort_by_key(|face| (face.0, face.1));
            let covers = |system: &mut cosmic_text::FontSystem, id, weight| {
                system.get_font(id, weight).is_some_and(|font| {
                    let map = font.as_swash().charmap();
                    ['中', 'あ', '한'].into_iter().all(|ch| map.map(ch) != 0)
                })
            };
            for (_, _, id, name, style, weight) in &faces {
                if *style != cosmic_text::fontdb::Style::Normal || !covers(system, *id, *weight) {
                    continue;
                }
                let slant = faces
                    .iter()
                    .find_map(|(_, _, id, family, style, weight)| {
                        if family != name
                            || *style == cosmic_text::fontdb::Style::Normal
                            || !covers(system, *id, *weight)
                        {
                            return None;
                        }
                        Some(if *style == cosmic_text::fontdb::Style::Oblique {
                            iced::font::Style::Oblique
                        } else {
                            iced::font::Style::Italic
                        })
                    })
                    .unwrap_or(iced::font::Style::Normal);
                return Some((crate::font_for_family(name).family, slant));
            }
            None
        })
    })
}

/// Preserve Vim's advances and use an available CJK face. Regular-only CJK
/// families stay upright under an italic highlight instead of showing tofu.
pub(crate) fn native_editor_glyph_font(
    primary: iced::Font,
    text: &str,
    bold: bool,
    italic: bool,
) -> iced::Font {
    let cjk = text
        .chars()
        .next()
        .filter(|ch| should_use_cjk_fallback_font(*ch))
        .and_then(|_| native_editor_cjk_font());
    iced::Font {
        family: cjk.map(|font| font.0).unwrap_or(primary.family),
        weight: if bold {
            iced::font::Weight::Bold
        } else {
            iced::font::Weight::Normal
        },
        style: if italic {
            cjk.map(|font| font.1).unwrap_or(iced::font::Style::Italic)
        } else {
            iced::font::Style::Normal
        },
        ..primary
    }
}

/// Font metrics are logical pixels, just like Vim's authoritative grid.
/// Match every font attribute and the current logical size; compare with the
/// current cell width after lookup so zoom/scale geometry cannot reuse a
/// previous decision. The font database is the same process-local database
/// used by primary metrics and native editor fallback resolution.
pub(crate) fn native_editor_font_matches_grid(font: iced::Font, metrics: Metrics) -> bool {
    if !(metrics.mono_advance_exact && metrics.font_size.is_finite() && metrics.font_size > 0.0) {
        return false;
    }
    NATIVE_ADVANCES.with(|cache| {
        cache
            .borrow_mut()
            .get(font, metrics.font_size, || {
                measure_mono_ascii_advance(font, metrics.font_size)
            })
            .is_some_and(|advance| advance == metrics.cell_w)
    })
}

#[derive(Default)]
struct NativeAdvanceCache {
    entries: std::collections::HashMap<(iced::Font, u32), Option<f32>>,
}

impl NativeAdvanceCache {
    fn get(
        &mut self,
        font: iced::Font,
        size: f32,
        measure: impl FnOnce() -> Option<f32>,
    ) -> Option<f32> {
        let key = (font, size.to_bits());
        if let Some(advance) = self.entries.get(&key) {
            return *advance;
        }
        let advance = measure();
        // Bound style/font/zoom combinations, including failed probes. A
        // miss always performs the same conservative full ASCII measurement.
        if self.entries.len() >= 256 {
            self.entries.clear();
        }
        self.entries.insert(key, advance);
        advance
    }
}

thread_local! {
    static NATIVE_ADVANCES: std::cell::RefCell<NativeAdvanceCache> =
        std::cell::RefCell::new(NativeAdvanceCache::default());
}

/// The primary font's advance width for printable ASCII at `font_size`,
/// measured through cosmic-text — the same library and version iced's
/// renderers shape with. Returns `None` when the font cannot be resolved or
/// the per-glyph advances are not exactly uniform: the caller then keeps the
/// heuristic cell width and per-cell glyph emission, so a mismatched
/// measurement can never shift the grid.
fn measure_mono_ascii_advance(font: iced::Font, font_size: f32) -> Option<f32> {
    use cosmic_text::{
        Attrs, Buffer, Family, Metrics as TextMetrics, Shaping, Stretch, Style, Weight,
    };

    if !(font_size.is_finite() && font_size > 0.0) {
        return None;
    }
    let family = match font.family {
        iced::font::Family::Name(name) => Family::Name(name),
        iced::font::Family::Serif => Family::Serif,
        iced::font::Family::SansSerif => Family::SansSerif,
        iced::font::Family::Cursive => Family::Cursive,
        iced::font::Family::Fantasy => Family::Fantasy,
        iced::font::Family::Monospace => Family::Monospace,
    };
    let weight = match font.weight {
        iced::font::Weight::Thin => 100,
        iced::font::Weight::ExtraLight => 200,
        iced::font::Weight::Light => 300,
        iced::font::Weight::Normal => 400,
        iced::font::Weight::Medium => 500,
        iced::font::Weight::Semibold => 600,
        iced::font::Weight::Bold => 700,
        iced::font::Weight::ExtraBold => 800,
        iced::font::Weight::Black => 900,
    };
    let stretch = match font.stretch {
        iced::font::Stretch::UltraCondensed => Stretch::UltraCondensed,
        iced::font::Stretch::ExtraCondensed => Stretch::ExtraCondensed,
        iced::font::Stretch::Condensed => Stretch::Condensed,
        iced::font::Stretch::SemiCondensed => Stretch::SemiCondensed,
        iced::font::Stretch::Normal => Stretch::Normal,
        iced::font::Stretch::SemiExpanded => Stretch::SemiExpanded,
        iced::font::Stretch::Expanded => Stretch::Expanded,
        iced::font::Stretch::ExtraExpanded => Stretch::ExtraExpanded,
        iced::font::Stretch::UltraExpanded => Stretch::UltraExpanded,
    };
    let style = match font.style {
        iced::font::Style::Normal => Style::Normal,
        iced::font::Style::Italic => Style::Italic,
        iced::font::Style::Oblique => Style::Oblique,
    };

    with_metrics_font_system(|font_system| {
        let mut buffer = Buffer::new(font_system, TextMetrics::new(font_size, font_size));
        buffer.set_size(Some(4096.0), Some(font_size * 2.0));
        let attrs = Attrs::new()
            .family(family)
            .weight(Weight(weight))
            .stretch(stretch)
            .style(style);
        // Printable ASCII in one Basic-shaping pass: advances there are raw
        // hmtx advances (no kerning or ligatures), identical to what iced's
        // Basic shaper produces for the same run.
        const PROBE: &str = "!\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~";
        buffer.set_text(PROBE, &attrs, Shaping::Basic, None);
        buffer.shape_until_scroll(font_system, false);
        let mut advance: Option<f32> = None;
        let mut glyphs = 0usize;
        for run in buffer.layout_runs() {
            for glyph in run.glyphs {
                if !(glyph.w.is_finite() && glyph.w > 0.0) {
                    return None;
                }
                if advance.is_some_and(|a| a != glyph.w) {
                    return None;
                }
                advance = Some(glyph.w);
                glyphs += 1;
            }
        }
        let advance = advance.filter(|_| glyphs == PROBE.chars().count())?;
        // Plausibility bound: a real monospace advance sits well inside
        // [0.3, 1.0] of the em size. Anything else means a different face was
        // resolved than the renderer will use; do not let it shift the grid.
        (advance >= font_size * 0.3 && advance <= font_size).then_some(advance)
    })
}

/// One narrow glyph may join the pending run only when the cell width IS the
/// primary font's measured advance: a shared shape pass then lands every
/// glyph exactly on its column. Fallback fonts (italics included) and
/// non-ASCII cells keep per-cell emission. Selection and inverse-video enter
/// through `fg`, so run-flush on `fg` change covers those boundaries;
/// backgrounds are painted per cell in their own pass and never break a run.
fn glyph_joins_run(
    metrics: Metrics,
    glyph: char,
    glyph_font: iced::Font,
    primary: iced::Font,
) -> bool {
    metrics.mono_advance_exact && glyph.is_ascii() && glyph_font == primary
}

fn terminal_glyph_font(
    ch: char,
    primary: iced::Font,
    cjk: Option<iced::Font>,
    symbol: Option<iced::Font>,
    math_symbol: Option<iced::Font>,
    nerd_symbol: Option<iced::Font>,
    italic: bool,
) -> iced::Font {
    if should_use_nerd_symbol_fallback_font(ch) {
        nerd_symbol.unwrap_or_else(|| symbol.unwrap_or(iced::Font::MONOSPACE))
    } else if should_use_math_symbol_fallback_font(ch) {
        math_symbol.unwrap_or_else(|| symbol.unwrap_or(iced::Font::MONOSPACE))
    } else if should_use_symbol_fallback_font(ch) {
        symbol.unwrap_or(iced::Font::MONOSPACE)
    } else if should_use_cjk_fallback_font(ch) {
        cjk.unwrap_or(primary)
    } else if italic {
        iced::Font {
            style: iced::font::Style::Italic,
            ..primary
        }
    } else {
        primary
    }
}

/// Basic shaping never falls back to another font, so any glyph the routed
/// family lacks renders as the .notdef box. Non-ASCII cells use Advanced
/// shaping, which searches every loaded system font for the glyph; ASCII
/// stays on the cheaper Basic shaper.
fn glyph_shaping(content: &str) -> text::Shaping {
    if content.is_ascii() {
        text::Shaping::Basic
    } else {
        text::Shaping::Advanced
    }
}

/// Layout width for a batched glyph run of `len` cells.
///
/// iced 0.14 lays out `fill_text` through its text cache, which ignores
/// `Text::wrapping`, so cosmic-text word-wraps at `bounds.width`. The run's
/// summed advances can land a few ULPs past `cw * len` (more so under a UI
/// scale), and a path then breaks at `/` or `-` with its tail drawn over the
/// next row. Left-aligned glyph placement never depends on this width and
/// clipping comes from `clip`, so one spare cell of headroom is free.
fn run_layout_width(cw: f32, len: usize) -> f32 {
    cw * (len + 1) as f32
}

/// Walk the sorted projected hits once per paint pass. A clipped row can
/// skip earlier matches without revisiting them for each remaining row.
fn take_search_row<'a>(remaining: &mut &'a [SearchMatch], row: usize) -> &'a [SearchMatch] {
    let skip = remaining.iter().take_while(|hit| hit.line < row).count();
    let hits = &remaining[skip..];
    let count = hits.iter().take_while(|hit| hit.line == row).count();
    let (current, rest) = hits.split_at(count);
    *remaining = rest;
    current
}

/// Draw a union of half-open intervals, splitting out the selected hit.
/// Every cell receives exactly one tint even for overlapping literal hits.
fn search_highlight_runs(
    hits: &[SearchMatch],
    current: Option<(usize, usize)>,
    mut draw: impl FnMut(usize, usize, bool),
) {
    let selected = |hit: &SearchMatch| current == Some((hit.line, hit.col_start));
    let mut hits = hits
        .iter()
        .filter(|hit| hit.col_start < hit.col_end)
        .peekable();
    while let Some(first) = hits.next() {
        let mut active = selected(first).then_some(first);
        let mut end = first.col_end;
        while let Some(hit) = hits.next_if(|hit| hit.col_start <= end) {
            end = end.max(hit.col_end);
            if selected(hit) {
                active = Some(hit);
            }
        }
        if let Some(hit) = active {
            if first.col_start < hit.col_start {
                draw(first.col_start, hit.col_start, false);
            }
            draw(hit.col_start, hit.col_end, true);
            if hit.col_end < end {
                draw(hit.col_end, end, false);
            }
        } else {
            draw(first.col_start, end, false);
        }
    }
}

/// Limit CPU shaping to cells near the actual paint clip. Native Vim split
/// views call the terminal painter only for the remaining separators/status
/// bands; shaping the entire hidden grid for every band would multiply work
/// by the number of splits. Two cells of slack retain a wide glyph whose
/// trailing cell intersects the clip and natural italic/font overhang.
fn clipped_cell_range(
    origin: f32,
    advance: f32,
    count: usize,
    clip_start: f32,
    clip_size: f32,
) -> std::ops::Range<usize> {
    if advance <= 0.0 || !advance.is_finite() {
        return 0..count;
    }
    let first = (((clip_start - origin) / advance).floor().max(0.0) as usize)
        .saturating_sub(2)
        .min(count);
    let last = ((((clip_start + clip_size - origin) / advance)
        .ceil()
        .max(0.0) as usize)
        .saturating_add(2))
    .min(count);
    first..last.max(first)
}

/// Clip for the collapsed-summary label. The label lays out with unbounded
/// width (like iced's own canvas text) because a finite width would wrap it
/// onto the next row for the reason `run_layout_width` gives; it is cut off
/// at `right` instead. `None` when no horizontal room is left.
fn summary_label_clip(clip: Rectangle, left: f32, right: f32) -> Option<Rectangle> {
    clip.intersection(&Rectangle {
        x: left,
        y: clip.y,
        width: right - left,
        height: clip.height,
    })
}

/// Adjacent cells with the same effective background share a snapped
/// rectangle. Inverse cells use the foreground palette including bold/dim.
/// A gap, even one occupied by an unpainted cell, always ends the span.
fn background_runs(
    row: &[TerminalCell],
    columns: std::ops::Range<usize>,
    theme: &Theme,
    palette: Option<&DynamicColorPalette>,
    default_fg: Color,
    solid_background: Option<Color>,
    mut paint: impl FnMut(usize, usize, Color),
) {
    use crate::terminal::Color as Ansi;
    let mut pending = None;
    for (col, cell) in row.iter().enumerate().take(columns.end).skip(columns.start) {
        if cell.flags.wide_continuation() {
            continue;
        }
        let bg = if cell.flags.inverse() {
            match cell.foreground {
                Ansi::Default => default_fg,
                color => resolve_fg_with_palette(
                    color,
                    theme,
                    palette,
                    cell.flags.bold(),
                    cell.flags.dim(),
                ),
            }
        } else {
            match cell.background {
                Ansi::Default => continue,
                color => resolve_bg_with_palette(color, theme, palette),
            }
        };
        // An explicit ANSI/RGB color equal to the palette background is
        // still an opaque cell whenever the wallpaper is visible.
        if Some(bg) == solid_background {
            continue;
        }
        let end = col + if cell.flags.wide() { 2 } else { 1 };
        if let Some((start, right, color)) = pending {
            if right == col && color == bg {
                pending = Some((start, end, bg));
                continue;
            }
            paint(start, right, color);
        }
        pending = Some((col, end, bg));
    }
    if let Some((start, end, color)) = pending {
        paint(start, end, color);
    }
}

fn solid_quad(bounds: Rectangle) -> Quad {
    Quad {
        bounds,
        border: Border::default(),
        shadow: Shadow::default(),
        snap: true,
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::{
        app_mouse_surface_eligible, block_action_button_visual, block_bookmark_notch_bounds,
        block_card_geometry, block_card_hover_contains, block_card_segments, block_card_shadow,
        block_card_stripe_bounds, block_card_visual, block_mouse_action,
        clipped_block_card_border_bounds, ctrl_link_eligible, glyph_joins_run, glyph_shaping,
        link_surface_eligible, measure_mono_ascii_advance, owns_mouse_release, run_layout_width,
        scrollbar_marker_rect, should_use_cjk_fallback_font, should_use_math_symbol_fallback_font,
        should_use_nerd_symbol_fallback_font, should_use_symbol_fallback_font,
        stable_summary_activation, summary_label_clip, terminal_glyph_font, unified_left_rail_hit,
        unified_zone_frame_visual, BlockCardKind, BlockCardSegment, BlockMouseAction,
        BlockPaintRow, CollapsedSummaryPaint, Metrics, MouseButton, SummaryPress, Theme,
        BLOCK_CARD_COMPACT_INSET, BLOCK_CARD_COMPACT_RADIUS, BLOCK_CARD_INSET, BLOCK_CARD_RADIUS,
        BLOCK_GUTTER_WIDTH, SCROLLBAR_WIDTH,
    };
    use crate::theme::ThemeExt;
    use iced::{Color, Point, Rectangle, Size};

    #[test]
    fn search_row_paint_skips_clipped_rows_and_preserves_overlapping_hits() {
        let hits = [0, 1, 1, 3, 5, 5, 5, 6].map(|line| super::SearchMatch {
            line,
            col_start: 1,
            col_end: 3,
        });
        let mut remaining = hits.as_slice();
        for row in [1, 2, 4, 5, 7, 8] {
            let expected: Vec<_> = hits.iter().copied().filter(|hit| hit.line == row).collect();
            assert_eq!(super::take_search_row(&mut remaining, row), expected);
            assert!(remaining.iter().all(|hit| hit.line > row));
        }
    }

    #[test]
    fn search_highlight_runs_tint_overlaps_once_and_never_cover_the_active_hit() {
        let hits = [(0, 2), (1, 3), (2, 4), (6, 6), (7, 9), (9, 10)].map(|(col_start, col_end)| {
            super::SearchMatch {
                line: 2,
                col_start,
                col_end,
            }
        });
        let runs = |current| {
            let mut result = Vec::new();
            super::search_highlight_runs(&hits, current, |start, end, active| {
                result.push((start, end, active));
            });
            result
        };
        assert_eq!(
            runs(Some((2, 1))),
            [(0, 1, false), (1, 3, true), (3, 4, false), (7, 10, false)]
        );
        for other in [None, Some((1, 1)), Some((2, 6))] {
            assert_eq!(runs(other), [(0, 4, false), (7, 10, false)]);
        }
    }

    #[test]
    fn native_style_advance_cache_binds_every_font_attribute_size_and_failure() {
        let mut cache = super::NativeAdvanceCache::default();
        let font = iced::Font::MONOSPACE;
        assert_eq!(cache.get(font, 14.0, || Some(8.0)), Some(8.0));
        assert_eq!(
            cache.get(font, 14.0, || panic!("warm style must not remeasure")),
            Some(8.0)
        );
        for alternate in [
            iced::Font {
                weight: iced::font::Weight::Bold,
                ..font
            },
            iced::Font {
                style: iced::font::Style::Italic,
                ..font
            },
            iced::Font {
                stretch: iced::font::Stretch::Expanded,
                ..font
            },
            iced::Font {
                family: iced::font::Family::SansSerif,
                ..font
            },
        ] {
            assert_eq!(cache.get(alternate, 14.0, || None), None);
            assert_eq!(
                cache.get(alternate, 14.0, || panic!("failed probes also stay warm")),
                None
            );
        }
        assert_eq!(cache.get(font, 15.0, || Some(9.0)), Some(9.0));
        for size in 1..300 {
            cache.get(font, size as f32, || None);
        }
        assert!(cache.entries.len() <= 256);
    }

    #[test]
    fn native_style_batching_requires_the_current_measured_grid() {
        let font = super::resolve_grid_font(iced::Font::MONOSPACE);
        for size in [12.0, 14.0, 18.9, 28.0] {
            let metrics = super::Metrics::with_font(font, size, 1.0, 0.0, false);
            for bold in [false, true] {
                for italic in [false, true] {
                    let style = super::native_editor_glyph_font(font, "ASCII", bold, italic);
                    let advance = super::measure_mono_ascii_advance(style, size);
                    assert_eq!(
                        super::native_editor_font_matches_grid(style, metrics),
                        metrics.mono_advance_exact && advance == Some(metrics.cell_w)
                    );
                    assert!(!super::native_editor_font_matches_grid(
                        style,
                        super::Metrics {
                            cell_w: metrics.cell_w + 0.25,
                            ..metrics
                        }
                    ));
                    assert!(!super::native_editor_font_matches_grid(
                        style,
                        super::Metrics {
                            mono_advance_exact: false,
                            ..metrics
                        }
                    ));
                }
            }
        }
        let metrics = super::Metrics::with_font(font, 14.0, 1.0, 0.0, false);
        assert!(
            !super::native_editor_font_matches_grid(
                iced::Font {
                    family: iced::font::Family::SansSerif,
                    ..font
                },
                metrics
            ),
            "a proportional fallback must keep authoritative per-cell placement"
        );
    }

    #[test]
    fn configured_terminal_font_uses_the_installed_grid_face_only_for_primary_text() {
        let missing = "Jterm missing terminal face 92ad7c00";
        let font = crate::resolve_mono_font(missing);
        // Missing CJK and icon families must not be silently mapped to a
        // Latin-only face by the primary grid's fallback policy.
        assert_eq!(
            crate::resolve_optional_font(Some(missing)),
            Some(iced::Font::with_name(missing))
        );
        assert_eq!(crate::resolve_optional_font(None), None);
        let fallback = super::resolve_grid_font(iced::Font::MONOSPACE);
        if fallback == iced::Font::MONOSPACE {
            // No installed fixed-width family in this build environment.
            return;
        }
        assert_eq!(font, fallback);
        let iced::font::Family::Name(name) = font.family else {
            panic!("expected an installed family");
        };
        assert_eq!(crate::resolve_mono_font(&name.to_ascii_lowercase()), font);
        for size in [12.0, 14.0, 18.9] {
            let grid = super::Metrics::with_font(font, size, 1.0, 2.0, false);
            assert!(grid.mono_advance_exact);
            assert_eq!(
                Some(grid.cell_w),
                super::measure_mono_ascii_advance(font, size)
            );
        }
    }

    #[test]
    fn missing_editor_font_resolves_a_real_monospace_family_before_bold_paint() {
        let missing = iced::Font::with_name("Jterm definitely unavailable font 7bd8ae21");
        let font = super::resolve_grid_font(missing);
        // Font-less build images can still compile all pure geometry tests.
        // GUI acceptance explicitly installs DejaVu/Noto and tests real pixels.
        if font == missing {
            return;
        }
        let normal = super::measure_mono_ascii_advance(font, 20.0)
            .expect("fallback must provide a measured monospace advance");
        for style in [iced::font::Style::Normal, iced::font::Style::Italic] {
            let bold = iced::Font {
                weight: iced::font::Weight::Bold,
                style,
                ..font
            };
            let advance = super::measure_mono_ascii_advance(bold, 20.0)
                .expect("bold/italic fallback must retain fixed character advances");
            assert!(
                (advance - normal).abs() < 0.01,
                "bold fallback width {advance} must match the cursor grid {normal}"
            );
        }
        assert_eq!(
            super::resolve_grid_font(font),
            font,
            "installed family choice must remain stable"
        );
    }

    #[test]
    fn clip_culling_keeps_wide_leads_and_overhang_without_shaping_hidden_grid() {
        let origin = 3.5;
        let advance = 8.25;
        let columns = 400;
        for x in -20..200 {
            for width in [0.5, advance, 80.0] {
                let range = super::clipped_cell_range(origin, advance, columns, x as f32, width);
                for column in 0..columns {
                    let left = origin + column as f32 * advance;
                    // A wide glyph's leading cell must survive when only its
                    // second cell is visible. Include natural italic overhang.
                    let intersects = left - advance * 0.25 < x as f32 + width
                        && left + advance * 2.25 > x as f32;
                    if intersects {
                        assert!(
                            range.contains(&column),
                            "clipped visible wide lead {column}"
                        );
                    }
                }
            }
        }
        let narrow = super::clipped_cell_range(origin, advance, columns, 400.0, advance);
        assert!(
            narrow.len() <= 6,
            "a separator band must not shape 400 hidden cells"
        );
        assert_eq!(
            super::clipped_cell_range(origin, advance, columns, origin, advance * columns as f32),
            0..columns
        );
    }

    #[test]
    fn chat_submit_hit_is_the_clipped_paint_rect_and_body_stays_above_footer() {
        use crate::chat_mode::{ChatRole, ChatRow};
        const ROWS: [ChatRow; 8] = {
            let row = ChatRow {
                role: ChatRole::Composer,
                role_header: false,
                group: 0,
                left_col: 0,
                command_cols: None,
                top: false,
                bottom: false,
                app_eligible: true,
                status_line: None,
                status_zone: None,
            };
            let mut rows = [row; 8];
            rows[0].top = true;
            rows[7].bottom = true;
            rows[7].app_eligible = false;
            rows
        };
        with_native_body(|widget, bounds| {
            widget.chat_rows = &ROWS;
            widget.blocks[7].host_spacer = true;
            let button = widget.chat_submit_geometry(bounds, &bounds).unwrap();
            let body = widget.organism_geometry(bounds, &bounds).unwrap();
            assert!(body.rect.y + body.rect.height <= button.y);
            let viewport = Rectangle {
                x: button.x + button.width / 2.0,
                ..bounds
            };
            let clipped = widget.chat_submit_geometry(bounds, &viewport).unwrap();
            assert!(clipped.width < button.width);
            assert!(!clipped.contains(Point::new(button.x + 0.1, button.center_y())));
            assert!(clipped.contains(Point::new(clipped.x + 0.1, clipped.center_y())));
            widget.focused = false;
            assert!(widget.chat_submit_geometry(bounds, &bounds).is_none());
        });
    }

    #[test]
    fn chat_pointer_geometry_rejects_horizontal_host_cells_and_outer_padding() {
        let mut terminal = crate::terminal::TerminalState::new(40, 24);
        terminal.process_batch("\x1b]133;A\x07$ \x1b]133;B\x07echo 中\r\n\x1b]133;C\x07answer\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07draft".as_bytes());
        let mut policy = crate::terminal::ProjectionPolicy::new();
        policy.set_chat(true);
        policy.set_native_chrome(false, 3);
        let projection = terminal.get_projected_viewport_with_state(
            true,
            &policy,
            &mut crate::terminal::ProjectionViewState::new(),
        );
        let theme = crate::theme::Theme::default();
        for font_size in [10.0, 16.0, 32.0] {
            let metrics = Metrics::new(font_size, 1.0, 4.0, true);
            let widget = super::TermWidget::new(
                projection.row_view(),
                (0, 0),
                true,
                crate::terminal::CursorShape::Block,
                true,
                &theme,
                metrics,
                iced::Font::MONOSPACE,
                None,
                None,
                None,
                None,
                Vec::new(),
                0,
                0,
            )
            .chat_rows(projection.chat_rows(), Some(&projection), None::<()>);
            let bounds = Rectangle {
                x: 10.0,
                y: 20.0,
                width: metrics.cell_w * 40.0
                    + metrics.padding * 2.0
                    + metrics.block_gutter_width()
                    + super::SCROLLBAR_WIDTH,
                height: metrics.cell_h * 24.0 + metrics.padding * 2.0,
            };
            for row in 0..24 {
                for col in 0..40 {
                    let pos = Point::new(
                        bounds.x
                            + metrics.padding
                            + metrics.block_gutter_width()
                            + (col as f32 + 0.5) * metrics.cell_w,
                        bounds.y + metrics.padding + (row as f32 + 0.5) * metrics.cell_h,
                    );
                    let real = projection
                        .view_to_raw(crate::terminal::ViewportCell { row, col })
                        .is_some();
                    assert_eq!(
                        widget.chat_terminal_point_allowed(pos, bounds, &bounds),
                        real
                    );
                    for button in [
                        super::MouseButton::Left,
                        super::MouseButton::Middle,
                        super::MouseButton::Right,
                    ] {
                        let mut state = super::State::default();
                        assert_eq!(state.consume_spacer_press(button, !real), !real);
                        if !real {
                            assert!(!super::owns_mouse_release(
                                &state.published_presses,
                                state.dragging,
                                false,
                                button
                            ));
                        }
                    }
                }
            }
            for pos in [
                Point::new(bounds.x + 1.0, bounds.center_y()),
                Point::new(bounds.center_x(), bounds.y + 1.0),
                Point::new(bounds.x - 1.0, bounds.y - 1.0),
            ] {
                assert!(!widget.chat_terminal_point_allowed(pos, bounds, &bounds));
            }
        }
    }

    // CPU only: construct plain snapshots and a widget value; never create a
    // renderer, window, font database, PTY, or event loop.
    fn with_native_body(test: impl FnOnce(&mut super::TermWidget<'_, ()>, Rectangle)) {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = crate::theme::Theme::default();
        let mut blocks = vec![BlockPaintRow::default(); 8];
        for (index, row) in blocks.iter_mut().enumerate().take(8) {
            row.card_group = Some(0);
            row.card_kind = BlockCardKind::Active;
            row.app_eligible = true;
            row.card_top = index == 0;
            row.card_bottom = index == 7;
        }
        let mut widget = super::TermWidget::new(
            projection.row_view(),
            (0, 0),
            true,
            crate::terminal::CursorShape::Block,
            true,
            &theme,
            Metrics::new(10.0, 1.0, 4.0, true),
            iced::Font::MONOSPACE,
            None,
            None,
            None,
            None,
            Vec::new(),
            0,
            0,
        )
        .blocks(blocks)
        .organism_body(
            Some(super::OrganismBody {
                status: String::new(),
                explanation: String::new(),
                life: "",
                block: terminal.raw_row_id_at_absolute(0).unwrap(),
                epoch: 9,
                sprite: crate::organism::LivePresentation::passive_presence().sprite,
                walking_sprite: crate::organism::LivePresentation::passive_presence()
                    .walking_sprite,
                frame: 0,
                wander: None,
                bottom: false,
                tone: None,
            }),
            None,
            None,
            |_| (),
        )
        .on_summary(projection.key(), |_| ());
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 600.0,
            height: 150.0,
        };
        test(&mut widget, bounds);
    }

    #[test]
    fn one_companion_geometry_moves_between_four_panes_without_leaving_a_body() {
        // Exercise the same geometry path used by native draw, including a
        // retained old body in a pane that just lost focus. No window or GPU
        // is needed to prove that the old primitive is withdrawn.
        for active in [0, 3, 1, 2, 0] {
            let mut bodies = 0;
            for pane in 0..4 {
                with_native_body(|widget, bounds| {
                    let old = widget.organism_geometry(bounds, &bounds).unwrap();
                    widget.focused = pane == active;
                    let visible =
                        widget.painted_organism_geometry(bounds, &bounds, Some(&old), 0, None);
                    assert_eq!(visible.is_some(), pane == active);
                    bodies += usize::from(visible.is_some());
                });
            }
            assert_eq!(bodies, 1);
        }
        with_native_body(|widget, bounds| {
            let old = widget.organism_geometry(bounds, &bounds).unwrap();
            widget.organism_body = None;
            assert!(widget
                .painted_organism_geometry(bounds, &bounds, Some(&old), 0, None)
                .is_none());
        });
    }

    #[test]
    fn native_body_geometry_uses_current_projection_and_real_card() {
        with_native_body(|widget, bounds| {
            let geometry = widget.organism_geometry(bounds, &bounds).unwrap();
            assert_eq!(geometry.epoch, 9);
            assert_eq!(Some(&geometry.projection), widget.projection_key.as_ref());
            assert_eq!(geometry.rect.y, 16.0);
            assert_eq!(geometry.rect.height, jterm_core::reference_organism::SIZE);
            // Moving only the native widget origin moves the body by the same
            // amount; it never acquires a viewport-bottom anchor.
            let moved = Rectangle { y: 24.0, ..bounds };
            let moved_geometry = widget.organism_geometry(moved, &moved).unwrap();
            assert_eq!(moved_geometry.rect.y, geometry.rect.y + 24.0);
            widget.blocks[0].card_top = false;
            assert!(widget.organism_geometry(bounds, &bounds).is_none());
        });
    }

    #[test]
    fn graphical_speech_stays_in_the_same_proven_blank_suffix() {
        with_native_body(|widget, bounds| {
            let body = widget.organism_geometry(bounds, &bounds).unwrap();
            assert!(widget.organism_speech_geometry(&body).is_none());
            widget.organism_expanded = true;
            let speech = widget.organism_speech_geometry(&body).unwrap();
            assert!(body.travel.includes(super::native_body_rect(speech)));
            assert!(speech.x + speech.width < body.rect.x);
            assert!(speech.y >= body.rect.y);
            assert!(speech.y + speech.height <= body.travel.y + body.travel.height);
            widget.blocks[5].card_bottom = true;
            widget.blocks[6].card_group = None;
            widget.blocks[7].card_group = None;
            assert!(
                widget.organism_geometry(bounds, &bounds).is_none(),
                "A six-row small-font card cannot fit the 64px contour"
            );
        });
    }

    #[test]
    fn native_body_rejects_styled_wide_link_and_nonblank_cells() {
        with_native_body(|widget, bounds| {
            let mut cells: Vec<_> = widget.grid.iter().map(<[_]>::to_vec).collect();
            let mut cases = vec![
                crate::terminal::TerminalCell {
                    character: 'x',
                    ..Default::default()
                },
                crate::terminal::TerminalCell {
                    character: '\0',
                    ..Default::default()
                },
            ];
            let mut styled = crate::terminal::TerminalCell::default();
            styled.flags.set_dim(true);
            cases.push(styled);
            let mut wide = crate::terminal::TerminalCell::default();
            wide.flags.set_wide_continuation(true);
            cases.push(wide);
            cases.push(crate::terminal::TerminalCell {
                hyperlink_id: crate::terminal::HyperlinkId::from_raw(1),
                ..Default::default()
            });
            for cell in cases {
                cells[2][50] = cell;
                // The same production geometry method receives an immutable
                // altered snapshot, with no parser or terminal I/O involved.
                let test_widget: super::TermWidget<'_, ()> = super::TermWidget {
                    grid: (&cells).into(),
                    organism_body: widget.organism_body.as_ref().map(|b| super::OrganismBody {
                        status: String::new(),
                        explanation: String::new(),
                        life: "",
                        block: b.block,
                        epoch: b.epoch,
                        sprite: b.sprite.clone(),
                        walking_sprite: b.walking_sprite.clone(),
                        frame: b.frame,
                        wander: b.wander,
                        bottom: b.bottom,
                        tone: b.tone,
                    }),
                    blocks: widget.blocks.clone(),
                    projection_key: widget.projection_key.clone(),
                    ..super::TermWidget::new(
                        &cells,
                        (0, 0),
                        true,
                        crate::terminal::CursorShape::Block,
                        true,
                        widget.theme,
                        widget.metrics,
                        iced::Font::MONOSPACE,
                        None,
                        None,
                        None,
                        None,
                        Vec::new(),
                        0,
                        0,
                    )
                };
                assert!(test_widget.organism_geometry(bounds, &bounds).is_none());
            }
        });
    }

    #[test]
    fn native_body_wander_freezes_hover_and_geometry_never_enters_by_itself() {
        with_native_body(|widget, bounds| {
            widget.organism_body.as_mut().unwrap().wander = Some(40);
            widget.organism_body.as_mut().unwrap().frame = 380;
            let initial = widget.organism_geometry(bounds, &bounds).unwrap();
            let point = Some((initial.rect.x + 2.0, initial.rect.y + 2.0));
            widget.organism_body.as_mut().unwrap().frame = 390;
            assert_ne!(
                widget.organism_geometry(bounds, &bounds),
                Some(initial.clone())
            );
            assert_eq!(
                widget.painted_organism_geometry(bounds, &bounds, Some(&initial), 380, point),
                Some(initial.clone())
            );
            let moved = widget
                .painted_organism_geometry(bounds, &bounds, Some(&initial), 380, None)
                .unwrap();
            assert!((moved.rect.x - initial.rect.x).abs() <= widget.metrics.cell_w + 0.001);
            assert_eq!(
                widget.painted_organism_geometry(bounds, &bounds, Some(&moved), 390, None),
                Some(moved.clone())
            );
            let mut pointer = crate::organism_block::Pointer::default();
            pointer.observe(Some(initial), point, false, false);
            assert_eq!(
                pointer.observe(Some(moved), point, true, false),
                Some(crate::organism_block::Edge::Geometry)
            );
            let shifted = Rectangle {
                x: bounds.x + 20.0,
                ..bounds
            };
            assert_ne!(
                widget
                    .painted_organism_geometry(shifted, &shifted, None, 0, point)
                    .unwrap()
                    .travel,
                widget.organism_geometry(bounds, &bounds).unwrap().travel
            );
        });
    }

    #[test]
    fn native_organism_colors_match_reference_state_hierarchy() {
        use crate::theme::ThemeExt as _;
        use jterm_core::organism::Tone;
        let theme = crate::theme::Theme::default();
        for (tone, ansi, card, body) in [
            (Tone::Quiet, 4, (0.70, 0.035), 0.32),
            (Tone::Success, 2, (0.55, 0.08), 0.50),
            (Tone::Error, 1, (0.70, 0.10), 0.55),
            (Tone::Warning, 3, (0.62, 0.07), 0.50),
        ] {
            assert_eq!(
                super::organism_tone_color(Some(tone), &theme),
                theme.ansi_color(ansi)
            );
            assert_eq!(super::organism_card_opacity(Some(tone)), card);
            assert_eq!(super::organism_body_border_opacity(Some(tone)), body);
        }
        assert_eq!(
            super::organism_card_opacity(Some(Tone::Active)),
            (0.90, 0.07)
        );
        assert_eq!(super::organism_card_opacity(None), (0.90, 0.07));
    }

    #[test]
    fn native_stride_tracks_real_steps_and_stops_for_hover_rest_or_reduced_motion() {
        with_native_body(|widget, bounds| {
            widget.organism_body.as_mut().unwrap().wander = Some(40);
            widget.organism_body.as_mut().unwrap().frame = 380;
            let initial = widget.organism_geometry(bounds, &bounds).unwrap();
            let mut state = super::State {
                body_geometry: Some(initial.clone()),
                body_frame: 380,
                ..Default::default()
            };
            widget.organism_body.as_mut().unwrap().frame = 390;
            let moved = widget
                .painted_organism_geometry(bounds, &bounds, Some(&initial), 380, None)
                .unwrap();
            assert_ne!(moved.rect.x, initial.rect.x);
            assert!(widget.organism_walking(Some(&moved), &state, None));
            state.body_geometry = Some(moved.clone());
            state.body_frame = 390;
            state.body_walking = true;
            assert!(
                widget.organism_walking(Some(&moved), &state, None),
                "same-frame redraw retains the stride"
            );
            let point = Some((moved.rect.x + 2.0, moved.rect.y + 2.0));
            assert!(!widget.organism_walking(Some(&moved), &state, point));
            widget.organism_body.as_mut().unwrap().frame = 391;
            assert!(
                !widget.organism_walking(Some(&moved), &state, None),
                "a new stationary frame rests"
            );
            let mut changed = moved.clone();
            changed.epoch += 1;
            assert!(!widget.organism_walking(Some(&changed), &state, None));
            for wander in [None, Some(0)] {
                widget.organism_body.as_mut().unwrap().wander = wander;
                assert!(!widget.organism_walking(Some(&initial), &state, None));
            }
            widget.organism_body = None;
            assert!(!widget.organism_walking(Some(&initial), &state, None));
        });
    }

    #[test]
    fn scrollbar_drag_keeps_grab_point_and_reaches_both_history_edges() {
        with_native_body(|widget, bounds| {
            widget.scrollback_len = 200;
            widget.scroll_offset = 0;
            widget.scrollbar_always = true;
            let (top, height, _, thumb_y, thumb_height) =
                widget.scrollbar_geometry(bounds).unwrap();
            for grab in [1.0, thumb_height / 2.0, thumb_height - 1.0] {
                assert_eq!(widget.offset_from_y(thumb_y + grab, bounds, grab), 0);
                assert_eq!(widget.offset_from_y(top + grab, bounds, grab), 200);
                assert_eq!(widget.offset_from_y(top - 100.0, bounds, grab), 200);
                assert_eq!(widget.offset_from_y(top + height + 100.0, bounds, grab), 0);
            }
        });
    }

    #[test]
    fn block_scrollbar_live_thumb_and_drag_fit_above_the_docked_prompt() {
        with_native_body(|widget, bounds| {
            widget.terminal_mode = crate::config::TerminalMode::Block;
            widget.shared_shell = true;
            widget.scrollback_len = 2_000;
            widget.canvas_position = Some(0.0);
            widget.canvas.dock_start = Some(6);
            for head in [false, true] {
                widget.canvas.head = head;
                let dock_y = widget.row_y(bounds, 6);
                let (top, height, _, thumb_y, thumb_height) =
                    widget.scrollbar_geometry(bounds).unwrap();
                assert!(top + height <= dock_y);
                assert_eq!(thumb_y + thumb_height, top + height);
                let grab = thumb_height / 2.0;
                assert_eq!(widget.exact_offset_from_y(dock_y - grab, bounds, grab), 0.0);
                assert_eq!(
                    widget.exact_offset_from_y(top + grab, bounds, grab),
                    2_000.0
                );
            }
        });
    }

    #[test]
    fn canvas_scrollbar_seek_keeps_the_exact_fraction_and_grab_point() {
        with_native_body(|widget, bounds| {
            widget.scrollback_len = 200;
            widget.canvas_position = Some(17.375);
            widget.scrollbar_always = true;
            let (top, height, _, thumb_y, thumb_height) =
                widget.scrollbar_geometry(bounds).unwrap();
            let grab = thumb_height * 0.25;
            assert!(
                (widget.exact_offset_from_y(thumb_y + grab, bounds, grab) - 17.375).abs() < 0.001
            );
            assert!(
                matches!(widget.scrollbar_input(thumb_y + grab, bounds, grab), super::MouseInput::ScrollToExact { offset } if (offset - 17.375).abs() < 0.001)
            );
            assert_eq!(widget.exact_offset_from_y(top + grab, bounds, grab), 200.0);
            assert_eq!(
                widget.exact_offset_from_y(top + height + 100.0, bounds, grab),
                0.0
            );
        });
    }

    #[test]
    fn native_header_hit_zones_match_paint_when_scrollbar_auto_hides() {
        with_native_body(|widget, bounds| {
            for (history, offset, always, visible) in [
                (0, 0, false, false),
                (100, 0, false, false),
                (100, 5, false, true),
                (100, 0, true, true),
            ] {
                widget.scrollback_len = history;
                widget.scroll_offset = offset;
                widget.scrollbar_always = always;
                assert_eq!(widget.scrollbar_geometry(bounds).is_some(), visible);
                let right = super::block_chrome_right(bounds, widget.metrics);
                let cw = widget.metrics.cell_w;
                assert_eq!(
                    super::native_header_action(
                        super::MouseButton::Left,
                        right - 2.0 * cw,
                        bounds,
                        widget.metrics,
                        false,
                        false
                    ),
                    Some(super::BlockMouseAction::Collapse)
                );
                assert_eq!(
                    super::native_header_action(
                        super::MouseButton::Left,
                        right - 5.0 * cw,
                        bounds,
                        widget.metrics,
                        false,
                        false
                    ),
                    Some(super::BlockMouseAction::Menu)
                );
                assert_eq!(
                    super::native_header_action(
                        super::MouseButton::Left,
                        right - 8.0 * cw,
                        bounds,
                        widget.metrics,
                        false,
                        false
                    ),
                    Some(super::BlockMouseAction::Replace)
                );
            }
        });
    }

    #[test]
    fn inline_status_toggle_is_host_only_and_hidden_controls_do_not_hit() {
        with_native_body(|widget, bounds| {
            widget.organism_status = Some(crate::organism::LivePresentation::passive_presence());
            widget.blocks[0].organism_status = Some((0, 1));
            widget.blocks[0].host_spacer = true;
            let point = Point::new(
                bounds.width
                    - widget.metrics.padding
                    - super::SCROLLBAR_WIDTH
                    - 2.0 * widget.metrics.cell_w,
                widget.metrics.padding + widget.metrics.cell_h * 0.5,
            );
            assert!(widget.organism_toggle_at(point, bounds, &bounds));
            let mut state = super::State::default();
            assert!(state.consume_spacer_press(super::MouseButton::Middle, true));
            assert!(state.consumed_presses[super::MouseButton::Middle.slot()]);
            assert!(!state.published_presses[super::MouseButton::Middle.slot()]);
            widget.focused = false;
            assert!(!widget.organism_toggle_at(point, bounds, &bounds));
            widget.focused = true;
            widget.blocks[0].organism_status = Some((1, 4));
            assert!(!widget.organism_toggle_at(point, bounds, &bounds));
            widget.blocks[0].organism_status = None;
            assert!(!widget.organism_toggle_at(point, bounds, &bounds));
        });
    }

    #[test]
    fn inline_status_toggle_rejects_unpainted_padding_and_row_inset() {
        with_native_body(|widget, bounds| {
            widget.organism_status = Some(crate::organism::LivePresentation::passive_presence());
            widget.blocks[0].organism_status = Some((0, 1));
            widget.blocks[0].host_spacer = true;
            let x = super::block_chrome_right(bounds, widget.metrics) - 2.0 * widget.metrics.cell_w;
            for y in [bounds.y + 0.5, bounds.y + widget.metrics.padding + 0.5] {
                assert!(
                    !widget.organism_toggle_at(Point::new(x, y), bounds, &bounds),
                    "unpainted top padding/inset must not toggle at y={y}"
                );
            }
        });
    }

    #[test]
    fn inline_status_toggle_matches_painted_edges_at_scaled_fonts() {
        with_native_body(|widget, original_bounds| {
            let bounds = Rectangle {
                x: 41.0,
                y: 23.0,
                ..original_bounds
            };
            widget.organism_status = Some(crate::organism::LivePresentation::passive_presence());
            for font in [10.0, 14.0, 28.0] {
                widget.metrics = Metrics::new(font, 1.0, 4.0, true);
                for rows in [1, 4] {
                    widget.blocks[0].organism_status = Some((0, rows));
                    let right = super::block_chrome_right(bounds, widget.metrics);
                    let top = bounds.y + widget.metrics.padding + if rows == 1 { 1.0 } else { 3.0 };
                    // These are the exact rectangle edges passed to chrome_text by draw.
                    let left = right - 3.0 * widget.metrics.cell_w;
                    let painted_right = right - widget.metrics.cell_w;
                    for x in [left + 0.25, painted_right - 0.25] {
                        assert!(
                            widget.organism_toggle_at(Point::new(x, top + 0.5), bounds, &bounds),
                            "painted toggle must hit: font={font}, rows={rows}, x={x}"
                        );
                    }
                    assert!(
                        !widget.organism_toggle_at(
                            Point::new(painted_right + 0.25, top + 0.5),
                            bounds,
                            &bounds
                        ),
                        "outside painted toggle must not hit: font={font}, rows={rows}"
                    );
                }
            }
        });
    }

    #[test]
    fn inline_status_toggle_keeps_visible_scrolled_header_fragment() {
        with_native_body(|widget, bounds| {
            widget.organism_status = Some(crate::organism::LivePresentation::passive_presence());
            widget.blocks[0].organism_status = Some((1, 4));
            widget.blocks[1].organism_status = Some((2, 4));
            widget.blocks[2].organism_status = Some((3, 4));
            let x = super::block_chrome_right(bounds, widget.metrics) - 2.0 * widget.metrics.cell_w;
            // The expanded toggle begins 3 px into its original first row. A one-row
            // scroll leaves its bottom 3 px visible at the start of the next row.
            let y = bounds.y + widget.metrics.padding + 1.0;
            assert!(widget.organism_toggle_at(Point::new(x, y), bounds, &bounds));
        });
    }

    #[test]
    fn inline_status_toggle_obeys_narrow_visibility_and_viewport_clip() {
        with_native_body(|widget, bounds| {
            widget.organism_status = Some(crate::organism::LivePresentation::passive_presence());
            widget.blocks[0].organism_status = Some((0, 1));
            for width in [189.0, 190.0, 220.0, 600.0] {
                let bounds = Rectangle { width, ..bounds };
                let point = Point::new(
                    super::block_chrome_right(bounds, widget.metrics) - 2.0 * widget.metrics.cell_w,
                    bounds.y + widget.metrics.padding + 2.0,
                );
                let visible =
                    width - widget.metrics.padding - super::SCROLLBAR_WIDTH - 16.0 >= 160.0;
                assert_eq!(widget.organism_toggle_at(point, bounds, &bounds), visible);
                let clip = Rectangle {
                    y: point.y + 1.0,
                    ..bounds
                };
                assert!(!widget.organism_toggle_at(point, bounds, &clip));
                let offscreen = Rectangle {
                    y: bounds.y + bounds.height + 1.0,
                    ..bounds
                };
                assert!(!widget.organism_toggle_at(point, bounds, &offscreen));
            }
            widget.blocks[0].organism_status = None;
            assert!(widget.organism_status_geometry(0, bounds).is_none());
        });
    }

    #[test]
    fn native_body_same_rect_new_projection_retires_core_ticket() {
        use jterm_core::organism_live::{
            LiveActivityKnowledge, LiveAttention, LiveAttentionError, LiveAttentionEvent,
            LiveAttentionInput,
        };
        use std::time::Duration;
        with_native_body(|widget, bounds| {
            let geometry = widget.organism_geometry(bounds, &bounds).unwrap();
            let mut pointer = crate::organism_block::Pointer::default();
            let mut attention = LiveAttention::default();
            attention.set_owner(Some(1));
            let ticket = attention.entry_offer().unwrap();
            let mut input = LiveAttentionInput {
                base_context: jterm_core::organism_daily::PreviewPose::Calm.context(),
                activity: LiveActivityKnowledge::KnownIdle,
                hard_eligible: true,
                hover_available: true,
                pointer_inside: true,
            };
            pointer.observe(Some(geometry.clone()), Some((0.0, 0.0)), false, false);
            let point = Some((geometry.rect.x + 1.0, geometry.rect.y + 1.0));
            assert_eq!(
                pointer.observe(Some(geometry.clone()), point, true, true),
                Some(crate::organism_block::Edge::Enter)
            );
            attention
                .advance(
                    Duration::ZERO,
                    &1,
                    input,
                    LiveAttentionEvent::PointerEntered { ticket },
                )
                .unwrap();
            // Identical pixels with a different immutable projection are a
            // new observation, never continued dwell on an old ticket.
            widget.projection_key.as_mut().unwrap().policy_revision += 1;
            let next = widget.organism_geometry(bounds, &bounds).unwrap();
            assert_eq!(next.rect, geometry.rect);
            assert_eq!(
                pointer.observe(Some(next.clone()), point, true, false),
                Some(crate::organism_block::Edge::Geometry)
            );
            input.hover_available = false;
            input.pointer_inside = false;
            attention
                .advance(
                    Duration::from_millis(300),
                    &1,
                    input,
                    LiveAttentionEvent::PointerLeft { ticket },
                )
                .unwrap();
            assert!(matches!(
                attention.advance(
                    Duration::from_millis(600),
                    &1,
                    input,
                    LiveAttentionEvent::CandidateDue { ticket }
                ),
                Err(LiveAttentionError::StaleTicket)
            ));
            assert_eq!(pointer.observe(Some(next), point, true, false), None);
        });
    }

    #[test]
    fn native_body_rejects_cursor_selection_ime_synthetic_and_clipping() {
        with_native_body(|widget, bounds| {
            widget.cursor.0 = 2;
            assert!(widget.organism_geometry(bounds, &bounds).is_none());
            widget.cursor.0 = 0;
            widget.selection = vec![Some((0, 1))];
            assert!(widget.organism_geometry(bounds, &bounds).is_none());
            widget.selection.clear();
            widget.preedit = Some(("composition".into(), None));
            assert!(widget.organism_geometry(bounds, &bounds).is_none());
            widget.preedit = None;
            widget.blocks[2].collapsed_summary = Some(CollapsedSummaryPaint {
                key: crate::terminal::SyntheticRowKey {
                    zone_id: 1,
                    policy_revision: 1,
                },
                hidden_display_rows: 1,
            });
            assert!(widget.organism_geometry(bounds, &bounds).is_none());
            widget.blocks[2].collapsed_summary = None;
            let clipped = Rectangle {
                height: 70.0,
                ..bounds
            };
            assert!(widget.organism_geometry(bounds, &clipped).is_none());
            widget.focused = false;
            assert!(widget.organism_geometry(bounds, &bounds).is_none());
        });
    }

    #[test]
    fn collapsed_summary_activation_requires_same_key_projection_and_no_drag() {
        let synthetic = crate::terminal::SyntheticRowKey {
            zone_id: 7,
            policy_revision: 3,
        };
        let projection = crate::terminal::ProjectionKey {
            source: crate::terminal::ProjectionSourceRevision {
                grid: 1,
                history: 2,
                row_identity: 3,
                alternate_screen: false,
            },
            scroll_offset: 0,
            rows: 4,
            cols: 20,
            mode: crate::terminal::ProjectionMode::Transformed,
            policy_revision: 3,
            policy_ids: std::sync::Arc::from([7]),
            block_spacing: false,
            plan_revision: 0,
            document_rows: 8,
        };
        let paint = CollapsedSummaryPaint {
            key: synthetic,
            hidden_display_rows: 4,
        };
        let press = |dragged| SummaryPress {
            key: synthetic,
            projection_key: projection.clone(),
            point: Point::ORIGIN,
            dragged,
        };

        assert!(stable_summary_activation(press(false), Some(paint), Some(&projection)).is_some());
        assert!(stable_summary_activation(press(true), Some(paint), Some(&projection)).is_none());
        let mut stale_projection = projection.clone();
        stale_projection.scroll_offset = 1;
        assert!(
            stable_summary_activation(press(false), Some(paint), Some(&stale_projection)).is_none()
        );
        assert!(stable_summary_activation(
            press(false),
            Some(CollapsedSummaryPaint {
                key: crate::terminal::SyntheticRowKey {
                    zone_id: 8,
                    policy_revision: 3,
                },
                hidden_display_rows: 4,
            }),
            Some(&projection),
        )
        .is_none());
    }

    #[test]
    fn block_card_press_contract_preserves_native_text_gestures() {
        let action = |button, selectable, header, shift, ctrl, count| {
            block_mouse_action(button, selectable, header, shift, ctrl, count)
        };

        assert_eq!(
            action(MouseButton::Left, true, true, false, false, 1),
            Some(BlockMouseAction::Replace)
        );
        // Ctrl alone retains header selection semantics; in output it remains
        // available to native link/text handling.
        assert_eq!(
            action(MouseButton::Left, true, true, false, true, 1),
            Some(BlockMouseAction::Replace)
        );
        assert_eq!(action(MouseButton::Left, true, false, false, true, 1), None);
        assert_eq!(
            action(MouseButton::Left, true, false, true, false, 1),
            Some(BlockMouseAction::Range)
        );
        assert_eq!(
            action(MouseButton::Left, true, false, true, true, 1),
            Some(BlockMouseAction::Toggle)
        );
        assert_eq!(
            action(MouseButton::Right, true, false, false, false, 1),
            Some(BlockMouseAction::Menu)
        );
        assert_eq!(
            action(MouseButton::Middle, true, true, false, false, 1),
            None
        );
        // Double/triple click always remains native, including on the header.
        assert_eq!(action(MouseButton::Left, true, true, false, false, 2), None);
        assert_eq!(action(MouseButton::Left, true, true, true, true, 3), None);
        // Live/running/alternate-screen rows never become block targets.
        assert_eq!(
            action(MouseButton::Right, false, true, false, false, 1),
            None
        );
    }

    #[test]
    fn link_gesture_requires_ctrl_single_left_and_a_real_link_surface() {
        assert!(ctrl_link_eligible(
            MouseButton::Left,
            1,
            true,
            false,
            link_surface_eligible(true, false, false),
        ));
        assert!(!ctrl_link_eligible(
            MouseButton::Left,
            1,
            true,
            false,
            link_surface_eligible(false, false, false),
        ));
        assert!(!ctrl_link_eligible(
            MouseButton::Left,
            1,
            true,
            false,
            link_surface_eligible(true, true, true),
        ));
        assert!(!ctrl_link_eligible(MouseButton::Left, 2, true, false, true,));
        assert!(!ctrl_link_eligible(
            MouseButton::Right,
            1,
            true,
            false,
            true,
        ));
        assert!(!ctrl_link_eligible(MouseButton::Left, 1, true, true, true,));
    }

    #[test]
    fn interleaved_buttons_own_their_independent_release_outside_the_pane() {
        let mut published = [false; 3];
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            published[button.slot()] = true;
        }
        for button in [MouseButton::Right, MouseButton::Left, MouseButton::Middle] {
            assert!(owns_mouse_release(&published, false, false, button));
            published[button.slot()] = false;
        }
        assert_eq!(published, [false; 3]);

        let none = [false; 3];
        assert!(owns_mouse_release(&none, false, true, MouseButton::Left,));
        assert!(!owns_mouse_release(
            &none,
            false,
            false,
            MouseButton::Middle,
        ));
        assert!(!owns_mouse_release(&none, false, false, MouseButton::Right,));
    }

    #[test]
    fn app_wheel_requires_live_grid_rows_and_columns() {
        // Primary-screen history is eligible only on the explicitly active
        // card row. Pre-zone scrollback is neither finalized nor app-owned.
        assert!(app_mouse_surface_eligible(true, true, false, true));
        assert!(!app_mouse_surface_eligible(true, true, false, false));
        // Padding and the scrollbar/right-side non-grid strip stay local.
        assert!(!app_mouse_surface_eligible(false, true, false, true));
        assert!(!app_mouse_surface_eligible(true, false, false, true));
        // Alternate/non-Block mode owns every *real* grid cell, not padding.
        assert!(app_mouse_surface_eligible(true, true, true, false));
        assert!(!app_mouse_surface_eligible(true, false, true, false));
    }

    #[test]
    fn block_gutter_is_reserved_before_column_zero() {
        let with_gutter = Metrics::new(10.0, 1.0, 2.0, true);
        let without_gutter = Metrics::new(10.0, 1.0, 2.0, false);
        assert_eq!(with_gutter.block_gutter_width(), BLOCK_GUTTER_WIDTH);
        assert_eq!(without_gutter.block_gutter_width(), 0.0);

        // 72px = 4px padding + 8px gutter + ten 6px cells. Turning the
        // gutter off recovers exactly one additional cell without overlap.
        assert_eq!(with_gutter.grid_size(72.0, 20.0).0, 10);
        assert_eq!(without_gutter.grid_size(72.0, 20.0).0, 11);
    }

    #[test]
    fn block_unified_bookmark_notch_renders_on_left_rail_without_gutter() {
        let bounds = Rectangle::new(Point::new(10.0, 20.0), Size::new(640.0, 400.0));
        let row = BlockPaintRow {
            bookmarked: true,
            card_kind: BlockCardKind::Finished,
            ..BlockPaintRow::default()
        };
        for padding in [0.0_f32, 2.0, 4.0, 8.0, 12.0] {
            let metrics = Metrics::new(14.0, 1.0, padding, false);
            assert_eq!(metrics.block_gutter_width(), 0.0);
            let ox = bounds.x + metrics.padding + metrics.block_gutter_width();
            let notch = block_bookmark_notch_bounds(
                crate::config::TerminalMode::Unified,
                bounds,
                bounds.y + metrics.padding,
                ox,
                metrics,
                &row,
            );
            assert!(
                notch.width >= 2.0 && notch.height >= 5.0,
                "Unified bookmark notch must stay crisp at padding={padding}, got {notch:?}"
            );
            assert!(notch.x >= bounds.x);
            if padding >= 2.0 {
                assert!(
                    notch.x + notch.width <= ox + 0.01,
                    "Unified bookmark notch must not intrude on column 0 at padding={padding}: {notch:?} vs ox={ox}"
                );
            }
            if padding >= 6.0 {
                assert!(
                    notch.width >= 4.0 && notch.x + notch.width <= ox - 0.99,
                    "Unified bookmark dot should sit cleanly on the rail with a gap before column 0 at padding={padding}: {notch:?}"
                );
            }
        }
    }

    #[test]
    fn block_unified_action_visual_uses_pill_border_accent_hover_and_theme_contrast() {
        for theme_name in ["dark", "light"] {
            let theme = Theme::get_theme(theme_name).unwrap_or_default();
            let fg = theme.terminal_foreground();
            let bg = theme.terminal_background();
            let accent = Theme::rgb_to_color32(theme.tabbar.active_border);

            let resting = block_action_button_visual(true, false, false, 16.0, fg, bg, accent);
            assert!(resting.background.is_some());
            assert_eq!(resting.border_width, 1.0);
            assert_eq!(resting.radius, 8.0);
            assert!(resting.border_color.a > 0.1);

            let hovered = block_action_button_visual(true, true, false, 16.0, fg, bg, accent);
            let hover_bg = hovered.background.expect("hover fill");
            assert_eq!(hovered.border_width, 1.0);
            assert_eq!(hovered.radius, 8.0);
            assert_eq!(hover_bg.r, accent.r);
            assert_eq!(hover_bg.g, accent.g);
            assert_eq!(hover_bg.b, accent.b);
            assert_eq!(hovered.border_color.r, accent.r);
            assert!(hovered.border_color.a >= 0.6);

            let composited = crate::blend(
                Color { a: 1.0, ..bg },
                Color { a: 1.0, ..accent },
                hover_bg.a,
            );
            let ink_opaque = Color {
                a: 1.0,
                ..hovered.ink
            };
            assert!(
                ink_opaque.relative_contrast(composited) >= 4.5,
                "Unified hover action ink must keep >= 4.5 contrast on {theme_name} theme"
            );
        }

        // Non-Unified modes preserve the existing borderless hover style.
        let non_unified = block_action_button_visual(
            false,
            false,
            false,
            16.0,
            Color::WHITE,
            Color::BLACK,
            Color::from_rgb8(80, 140, 255),
        );
        assert!(non_unified.background.is_none());
        assert_eq!(non_unified.border_width, 0.0);
    }

    #[test]
    fn block_unified_left_rail_hit_is_strictly_left_of_col_zero_and_app_mouse_safe() {
        let bounds = Rectangle::new(Point::new(10.0, 20.0), Size::new(640.0, 400.0));
        let metrics = Metrics::new(14.0, 1.0, 6.0, false);
        assert_eq!(metrics.block_gutter_width(), 0.0);
        let grid_left = bounds.x + metrics.padding + metrics.block_gutter_width();

        // Strictly inside left semantic rail strip -> selects Unified zone.
        let rail_pt = Point::new(bounds.x + 2.5, bounds.y + 30.0);
        assert!(unified_left_rail_hit(
            crate::config::TerminalMode::Unified,
            rail_pt,
            bounds,
            grid_left,
            true,
            true,
            false,
            false,
        ));
        assert_eq!(
            block_mouse_action(MouseButton::Left, true, true, false, false, 1),
            Some(BlockMouseAction::Replace)
        );

        // Column 0 and beyond remain strictly native text selection.
        let col0_pt = Point::new(grid_left, bounds.y + 30.0);
        assert!(!unified_left_rail_hit(
            crate::config::TerminalMode::Unified,
            col0_pt,
            bounds,
            grid_left,
            true,
            true,
            false,
            false,
        ));

        // Guarded against app mouse reporting, collapsed summaries, non-finalized
        // (alt-screen/active) rows, non-Unified modes, and zero-padding edges.
        assert!(!unified_left_rail_hit(
            crate::config::TerminalMode::Unified,
            rail_pt,
            bounds,
            grid_left,
            true,
            true,
            false,
            true,
        ));
        assert!(!unified_left_rail_hit(
            crate::config::TerminalMode::Unified,
            rail_pt,
            bounds,
            grid_left,
            true,
            false,
            false,
            false,
        ));
        assert!(!unified_left_rail_hit(
            crate::config::TerminalMode::Unified,
            rail_pt,
            bounds,
            grid_left,
            true,
            true,
            true,
            false,
        ));
        assert!(!unified_left_rail_hit(
            crate::config::TerminalMode::Block,
            rail_pt,
            bounds,
            grid_left,
            true,
            true,
            false,
            false,
        ));
        assert!(!unified_left_rail_hit(
            crate::config::TerminalMode::Unified,
            Point::new(bounds.x, bounds.y + 30.0),
            bounds,
            bounds.x,
            true,
            true,
            false,
            false,
        ));
    }

    #[test]
    fn block_unified_zone_frame_visual_adds_symmetrical_selected_and_hover_hairlines() {
        let fg = Color::from_rgb8(220, 226, 236);
        let accent = Color::from_rgb8(88, 166, 255);
        let stripe = Color::from_rgb8(88, 214, 152);

        // Active selected zone at row 0 gets symmetrical top & bottom accent hairlines.
        let selected_top = BlockCardSegment {
            group: 1,
            start_row: 0,
            end_row: 2,
            real_top: true,
            real_bottom: true,
            kind: BlockCardKind::Finished,
            selected: true,
            selection_active: true,
            stripe: Some(stripe),
            stripe_strong: true,
        };
        let sel_visual = unified_zone_frame_visual(selected_top, false, false, fg, accent, stripe);
        let top = sel_visual
            .top_hairline
            .expect("selected top accent hairline");
        let bottom = sel_visual
            .bottom_hairline
            .expect("selected bottom accent hairline");
        assert_eq!((top.r, top.g, top.b), (accent.r, accent.g, accent.b));
        assert_eq!(
            (bottom.r, bottom.g, bottom.b),
            (accent.r, accent.g, accent.b)
        );
        assert!(top.a >= 0.5 && bottom.a >= 0.5);

        // Viewport-clipped selected zone omits false bottom edge when !real_bottom.
        let clipped_selected = BlockCardSegment {
            real_bottom: false,
            ..selected_top
        };
        let clipped_visual =
            unified_zone_frame_visual(clipped_selected, false, false, fg, accent, stripe);
        assert!(clipped_visual.top_hairline.is_some());
        assert!(clipped_visual.bottom_hairline.is_none());

        // Hovering the left rail widens the rail and lights up accent hairlines.
        let unselected = BlockCardSegment {
            start_row: 3,
            end_row: 5,
            selected: false,
            selection_active: false,
            stripe_strong: false,
            ..selected_top
        };
        let rest = unified_zone_frame_visual(unselected, false, false, fg, accent, stripe);
        let body_hover = unified_zone_frame_visual(unselected, true, false, fg, accent, stripe);
        let rail_hover = unified_zone_frame_visual(unselected, true, true, fg, accent, stripe);
        assert!(rest.bottom_hairline.is_none());
        assert!(body_hover.bottom_hairline.is_some());
        assert!(rail_hover.rail_width > rest.rail_width);
        assert!(rail_hover.rail_alpha > body_hover.rail_alpha);
        let rail_top = rail_hover.top_hairline.expect("rail hover top accent");
        assert_eq!(
            (rail_top.r, rail_top.g, rail_top.b),
            (accent.r, accent.g, accent.b)
        );
    }

    #[test]
    fn block_unified_scrollbar_markers_span_inset_track_and_split_coincident_failure_bookmark() {
        let sb_x = 500.0;
        let track_top = 12.0;
        let track_h = 300.0;

        let fail_solo = scrollbar_marker_rect(sb_x, track_top, track_h, 0.25, false, false);
        let mark_solo = scrollbar_marker_rect(sb_x, track_top, track_h, 0.75, true, false);
        assert!(fail_solo.bounds.x > sb_x);
        assert!(fail_solo.bounds.width >= SCROLLBAR_WIDTH - 2.0);
        assert!(mark_solo.bounds.x > sb_x);
        assert!(mark_solo.bounds.width >= SCROLLBAR_WIDTH - 2.0);
        assert!(mark_solo.bounds.height >= 3.0);
        assert!(mark_solo.radius > 0.0);

        // Coincident failure + bookmark split cleanly without overlapping each other.
        let fail_co = scrollbar_marker_rect(sb_x, track_top, track_h, 0.5, false, true);
        let mark_co = scrollbar_marker_rect(sb_x, track_top, track_h, 0.5, true, true);
        assert_eq!(fail_co.bounds.x, sb_x);
        assert!(mark_co.bounds.x >= fail_co.bounds.x + fail_co.bounds.width);
        assert!(mark_co.bounds.x + mark_co.bounds.width <= sb_x + SCROLLBAR_WIDTH + 0.01);

        // Clamped endpoints stay strictly inside the scrollbar track.
        let end = scrollbar_marker_rect(sb_x, track_top, track_h, 1.5, true, false);
        assert!(end.bounds.y + end.bounds.height <= track_top + track_h + 0.01);

        // Both dark & light themes keep >= 4.5 contrast for red/amber scrollbar markers.
        for name in ["dark", "light"] {
            let theme = Theme::get_theme(name).unwrap_or_default();
            let bg = theme.terminal_background();
            let fg = theme.terminal_foreground();
            let red = crate::theme::legible_accent(theme.ansi_color(1), bg, fg);
            let amber = crate::theme::legible_accent(theme.ansi_color(3), bg, fg);
            assert!(
                red.relative_contrast(bg) >= 4.5,
                "red scrollbar tick on {name}"
            );
            assert!(
                amber.relative_contrast(bg) >= 4.5,
                "amber scrollbar tick on {name}"
            );
        }
    }

    #[test]
    fn card_segments_batch_rows_and_preserve_real_viewport_edges() {
        let mut rows = vec![BlockPaintRow::default(); 6];
        for row in &mut rows[..3] {
            row.card_group = Some(4);
            row.card_kind = BlockCardKind::Failed;
            row.card_selected = true;
            row.stripe = Some(Color::from_rgb8(200, 40, 30));
        }
        // This card entered from above, so its first visible row is not a real
        // top. Its bottom is retained inside the viewport.
        rows[2].card_bottom = true;
        for row in &mut rows[4..] {
            row.card_group = Some(9);
            row.card_kind = BlockCardKind::Active;
            row.stripe = Some(Color::from_rgb8(80, 180, 255));
        }
        rows[4].card_top = true;
        rows[5].card_bottom = true;

        let segments = block_card_segments(&rows);
        assert_eq!(segments.len(), 2, "one draw segment per visible card");
        assert_eq!((segments[0].start_row, segments[0].end_row), (0, 3));
        assert!(!segments[0].real_top, "viewport clip is not a card top");
        assert!(segments[0].real_bottom);
        assert!(segments[0].selected);
        assert_eq!(segments[1].kind, BlockCardKind::Active);
        assert!(segments[1].real_top);
        assert!(segments[1].real_bottom, "live card seals at grid bottom");
    }

    fn segment(real_top: bool, real_bottom: bool) -> BlockCardSegment {
        BlockCardSegment {
            group: 1,
            start_row: 2,
            end_row: 5,
            kind: BlockCardKind::Finished,
            real_top,
            real_bottom,
            selected: false,
            selection_active: false,
            stripe: Some(Color::from_rgb8(10, 200, 40)),
            stripe_strong: false,
        }
    }

    #[test]
    fn adjacent_block_cards_share_four_and_two_pixel_seams_at_every_font_scale() {
        let bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 640.0,
            height: 480.0,
        };
        for cell_height in [8.0, 14.0, 20.0, 32.0, 48.0] {
            for (compact, expected) in [(false, 4.0), (true, 2.0)] {
                let first_segment = segment(true, true);
                let next_segment = BlockCardSegment {
                    start_row: first_segment.end_row,
                    end_row: first_segment.end_row + 3,
                    ..first_segment
                };
                let first =
                    block_card_geometry(bounds, 620.0, 0.0, cell_height, first_segment, compact);
                let next =
                    block_card_geometry(bounds, 620.0, 0.0, cell_height, next_segment, compact);
                assert_eq!(next.body.y - (first.body.y + first.body.height), expected);
                assert_eq!(first.body.x, next.body.x);
                assert_eq!(first.body.width, next.body.width);
            }
        }
        // Tiny rows still keep positive paint inside their source span.
        let tiny = block_card_geometry(bounds, 620.0, 0.0, 0.5, segment(true, true), false);
        assert!(tiny.body.height > 0.0);
        assert!(tiny.body.y >= 1.0);
        assert!(tiny.body.y + tiny.body.height <= 2.5);
    }

    #[test]
    fn card_geometry_is_paint_only_clipped_and_clear_of_scrollbar() {
        let bounds = Rectangle {
            x: 10.0,
            y: 4.0,
            width: 300.0,
            height: 180.0,
        };
        // Track begins at x=288 after right padding; cards must end before it.
        let normal = block_card_geometry(bounds, 288.0, 6.0, 10.0, segment(false, true), false);
        assert_eq!(normal.body.x, bounds.x + BLOCK_CARD_INSET);
        assert_eq!(normal.body.y, 26.0, "clipped top gets no synthetic gap");
        assert_eq!(normal.body.y + normal.body.height, 54.0);
        assert_eq!(normal.body.x + normal.body.width, 288.0 - BLOCK_CARD_INSET);
        assert!(normal.body.x + normal.body.width <= 288.0);
        assert_eq!(normal.radius.top_left, 0.0);
        assert_eq!(normal.radius.top_right, 0.0);
        assert_eq!(normal.radius.bottom_left, BLOCK_CARD_RADIUS);
        assert_eq!(normal.radius.bottom_right, BLOCK_CARD_RADIUS);

        let clipped_both =
            block_card_geometry(bounds, 288.0, 6.0, 10.0, segment(false, false), false);
        assert_eq!(
            clipped_both.body.y + clipped_both.body.height,
            56.0,
            "clipped bottom gets no synthetic gap"
        );
        assert_eq!(clipped_both.radius.bottom_left, 0.0);
        assert_eq!(clipped_both.radius.bottom_right, 0.0);

        let compact = block_card_geometry(bounds, 288.0, 6.0, 10.0, segment(true, true), true);
        assert_eq!(compact.body.x, bounds.x + BLOCK_CARD_COMPACT_INSET);
        assert_eq!(compact.radius.top_left, BLOCK_CARD_COMPACT_RADIUS);
        assert_eq!(compact.radius.bottom_right, BLOCK_CARD_COMPACT_RADIUS);

        // Density changes card paint only; the PTY/grid calculation stays the
        // one Metrics value used by both modes.
        let metrics = Metrics::new(10.0, 1.0, 2.0, true);
        assert_eq!(metrics.grid_size(300.0, 180.0), (48, 14));
    }

    #[test]
    fn card_stripe_stays_inside_resize_safe_clickable_gutter() {
        let widget = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 300.0,
            height: 100.0,
        };
        let body = Rectangle {
            x: BLOCK_CARD_INSET,
            y: 1.0,
            width: 260.0,
            height: 40.0,
        };
        let normal = block_card_stripe_bounds(widget, body, 3.0, BLOCK_GUTTER_WIDTH);
        assert_eq!(normal.x, 5.0, "stripe clears the 5px resize grip");
        assert_eq!(normal.x + normal.width, body.x);
        assert!(normal.x < BLOCK_GUTTER_WIDTH);

        let strong = block_card_stripe_bounds(widget, body, 5.0, BLOCK_GUTTER_WIDTH + 2.0);
        assert_eq!(strong.x, 5.0);
        assert!(strong.x < BLOCK_GUTTER_WIDTH);
        assert!(strong.x + strong.width > body.x);

        // Zero terminal padding puts column zero exactly at the 8px gutter
        // edge. Even the strong stripe must shrink instead of covering it.
        let zero_padding = block_card_stripe_bounds(widget, body, 5.0, BLOCK_GUTTER_WIDTH);
        assert_eq!(zero_padding.x + zero_padding.width, BLOCK_GUTTER_WIDTH);
    }

    #[test]
    fn card_hover_excludes_scrollbar_and_right_inset() {
        let widget = Rectangle {
            x: 0.0,
            y: 0.0,
            width: 300.0,
            height: 100.0,
        };
        let body = Rectangle {
            x: 8.0,
            y: 10.0,
            width: 270.0,
            height: 40.0,
        };
        assert!(block_card_hover_contains(widget, body, 4.0, 20.0));
        assert!(block_card_hover_contains(widget, body, 277.0, 20.0));
        assert!(!block_card_hover_contains(widget, body, 278.0, 20.0));
        assert!(!block_card_hover_contains(widget, body, 290.0, 20.0));
    }

    #[test]
    fn clipped_card_border_has_only_real_horizontal_caps() {
        let body = Rectangle {
            x: 8.0,
            y: 10.0,
            width: 120.0,
            height: 60.0,
        };
        let clipped = clipped_block_card_border_bounds(body, false, true, 2.0);
        assert!(clipped[0].is_some() && clipped[1].is_some());
        assert!(clipped[2].is_none(), "viewport top is not a card cap");
        assert_eq!(clipped[3].expect("real bottom").y, 68.0);

        let continuing = clipped_block_card_border_bounds(body, false, false, 1.0);
        assert!(continuing[0].is_some() && continuing[1].is_some());
        assert!(continuing[2].is_none() && continuing[3].is_none());
    }

    #[test]
    fn card_visuals_follow_theme_relative_state_precedence() {
        let fg = Color::from_rgb8(220, 220, 220);
        let accent = Color::from_rgb8(80, 180, 255);
        let red = Color::from_rgb8(205, 49, 49);

        let mut failed_segment = segment(true, true);
        failed_segment.kind = BlockCardKind::Failed;
        failed_segment.stripe = Some(red);
        let failed = block_card_visual(failed_segment, fg, accent, false, 1.0);
        assert_eq!(
            (
                failed.background.r,
                failed.background.g,
                failed.background.b
            ),
            (red.r, red.g, red.b)
        );
        assert!((failed.background.a - 0.11).abs() < f32::EPSILON);

        let mut background_segment = segment(true, true);
        background_segment.kind = BlockCardKind::Background;
        background_segment.stripe = Some(accent);
        let background = block_card_visual(background_segment, fg, accent, false, 1.0);
        assert_eq!(
            (background.background.r, background.background.g),
            (accent.r, accent.g)
        );
        assert!((background.background.a - 0.07).abs() < f32::EPSILON);

        let mut active_segment = segment(true, true);
        active_segment.kind = BlockCardKind::Active;
        active_segment.stripe = Some(accent);
        let active = block_card_visual(active_segment, fg, accent, false, 1.0);
        assert!((active.border.a - 0.32).abs() < f32::EPSILON);
        assert_eq!(active.shadow.blur_radius, 0.0);

        failed_segment.selected = true;
        failed_segment.selection_active = true;
        let selected = block_card_visual(failed_segment, fg, accent, true, 1.0);
        assert_eq!(selected.border_width, 2.0);
        assert!((selected.border.a - 0.92).abs() < f32::EPSILON);
        assert!(
            selected.shadow.blur_radius > 0.0,
            "the focused selection glows"
        );
        assert_eq!(
            block_card_shadow(segment(false, true), selected.shadow).blur_radius,
            0.0,
            "a clipped selection still never paints a shadow cap"
        );
        assert_eq!(
            (selected.background.r, selected.background.b),
            (accent.r, accent.b)
        );

        assert_eq!(
            block_card_shadow(segment(true, true), active.shadow).blur_radius,
            0.0
        );
        assert_eq!(
            block_card_shadow(segment(false, true), active.shadow).blur_radius,
            0.0,
            "viewport clipping must not manufacture a horizontal shadow cap"
        );
    }

    #[test]
    fn completed_history_is_flat_but_interaction_states_remain_visible() {
        let fg = Color::WHITE;
        let accent = Color::from_rgb(0.2, 0.5, 0.9);
        let mut history = segment(true, true);
        history.kind = BlockCardKind::Finished;
        let resting = block_card_visual(history, fg, accent, false, 1.0);
        assert_eq!(resting.background.a, 0.0);
        assert_eq!(resting.border_width, 0.0);
        let hovered = block_card_visual(history, fg, accent, true, 1.0);
        assert!(hovered.background.a > 0.0);
        assert!(hovered.border_width > 0.0);
        assert_eq!(hovered.shadow.blur_radius, 0.0);
        history.selected = true;
        let selected = block_card_visual(history, fg, accent, false, 1.0);
        assert!(selected.background.a > 0.0);
        assert!(selected.border.a > 0.0);
    }

    #[test]
    fn batched_runs_never_wrap_inside_iced_text_cache() {
        use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics as TextMetrics, Shaping};

        // Mirror iced 0.14's cached `fill_text` layout: bounds and size are
        // multiplied by the UI scale, and cosmic-text's default wrap applies
        // because the cache drops `Text::wrapping`.
        let runs = [
            "/home/ubuntu/projects/frost/data/io.github.beamiter.frost.desktop",
            "/home/ubuntu/.local/share/frost/workflows/.docker-tail-logs.yaml.install.s77abc",
            "/home/ubuntu/.local/share/icons/hicolor/128x128/apps/.io.github.beamiter.frost.png.install.FjDCJb",
            "--ignore-theme-index",
        ];
        let mut font_system = FontSystem::new();
        let mut checked = 0;
        for font_size in [12.0f32, 14.0, 19.0, 20.0, 21.0, 22.0] {
            let Some(cw) = measure_mono_ascii_advance(iced::Font::MONOSPACE, font_size) else {
                continue;
            };
            for scale in [0.9f32, 1.0, 1.1, 1.25, 1.5, 2.0] {
                for run in runs {
                    let size = font_size * scale;
                    let mut buffer =
                        Buffer::new(&mut font_system, TextMetrics::new(size, size * 1.2));
                    buffer.set_size(
                        Some(run_layout_width(cw, run.chars().count()) * scale),
                        Some(size * 1.2),
                    );
                    buffer.set_text(
                        run,
                        &Attrs::new().family(Family::Monospace),
                        Shaping::Basic,
                        None,
                    );
                    buffer.shape_until_scroll(&mut font_system, false);
                    assert_eq!(
                        buffer.layout_runs().count(),
                        1,
                        "{run:?} wrapped at font size {font_size}, scale {scale}"
                    );
                    checked += 1;
                }
            }
        }
        // Fontless environments keep per-cell emission and never batch.
        if checked == 0 {
            assert!(
                !Metrics::with_font(iced::Font::MONOSPACE, 14.0, 1.0, 2.0, false)
                    .mono_advance_exact
            );
        }
    }

    #[test]
    fn native_editor_cjk_plugin_styles_shape_real_glyphs_instead_of_notdef() {
        use cosmic_text::{
            Attrs, Buffer, Family, FontSystem, Metrics as TextMetrics, Shaping, Style, Weight,
        };

        // Distribution CI provides Noto CJK. A fontless unit-test host cannot
        // certify glyph coverage and keeps the ordinary advanced fallback.
        if super::native_editor_cjk_font().is_none() {
            return;
        }
        let mut system = FontSystem::new();
        for bold in [false, true] {
            for italic in [false, true] {
                let font =
                    super::native_editor_glyph_font(iced::Font::MONOSPACE, "中", bold, italic);
                let iced::font::Family::Name(name) = font.family else {
                    panic!("installed CJK family must be selected explicitly");
                };
                let attrs = Attrs::new()
                    .family(Family::Name(name))
                    .weight(if bold { Weight::BOLD } else { Weight::NORMAL })
                    .style(match font.style {
                        iced::font::Style::Italic => Style::Italic,
                        iced::font::Style::Oblique => Style::Oblique,
                        iced::font::Style::Normal => Style::Normal,
                    });
                let mut buffer = Buffer::new(&mut system, TextMetrics::new(20.0, 25.0));
                buffer.set_size(Some(f32::INFINITY), Some(25.0));
                buffer.set_text("中文界", &attrs, Shaping::Advanced, None);
                buffer.shape_until_scroll(&mut system, false);
                let runs: Vec<_> = buffer.layout_runs().collect();
                assert_eq!(runs.len(), 1);
                assert_eq!(runs[0].glyphs.len(), 3);
                assert!(
                    runs[0].glyphs.iter().all(|g| g.glyph_id != 0),
                    "bold={bold}, italic={italic}, font={font:?}"
                );
            }
        }
    }

    #[test]
    fn collapsed_summary_label_is_clipped_not_wrapped() {
        use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics as TextMetrics, Shaping};

        let clip = Rectangle {
            x: 0.0,
            y: 10.0,
            width: 800.0,
            height: 400.0,
        };
        let label = summary_label_clip(clip, 20.0, 300.0).expect("room for the label");
        assert_eq!((label.x, label.width), (20.0, 280.0));
        assert_eq!((label.y, label.height), (clip.y, clip.height));
        assert_eq!(
            summary_label_clip(clip, 20.0, 900.0).map(|r| r.width),
            Some(780.0),
            "the label never paints outside the widget clip"
        );
        assert!(summary_label_clip(clip, 300.0, 300.0).is_none());
        assert!(summary_label_clip(clip, 300.0, 200.0).is_none());

        // The unbounded layout iced's cache receives stays one line with
        // finite glyph positions, however narrow the pane is.
        let mut font_system = FontSystem::new();
        let mut buffer = Buffer::new(&mut font_system, TextMetrics::new(18.9, 25.2));
        buffer.set_size(Some(f32::INFINITY), Some(25.2));
        buffer.set_text(
            "▸ 1234 output rows hidden — click to expand",
            &Attrs::new().family(Family::Monospace),
            Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(&mut font_system, false);
        let runs: Vec<_> = buffer.layout_runs().collect();
        assert!(runs.len() <= 1);
        for run in runs {
            assert!(run.line_w.is_finite());
            assert!(run
                .glyphs
                .iter()
                .all(|g| g.x.is_finite() && g.w.is_finite()));
        }
    }

    #[test]
    fn non_ascii_glyphs_use_advanced_shaping_for_font_fallback() {
        use iced::advanced::text::Shaping;
        // ASCII stays on the fast path.
        assert_eq!(glyph_shaping("A"), Shaping::Basic);
        assert_eq!(glyph_shaping("ls -la"), Shaping::Basic);
        // Symbols the routed fallback font may lack (e.g. U+23BF `⎿` is
        // missing from DejaVu Sans Mono) need Advanced shaping so
        // cosmic-text can fall back across the system font database.
        assert_eq!(glyph_shaping("⎿"), Shaping::Advanced);
        assert_eq!(glyph_shaping("※"), Shaping::Advanced);
        assert_eq!(glyph_shaping("中"), Shaping::Advanced);
    }

    #[test]
    fn terminal_symbols_use_fallback_font() {
        assert!(should_use_symbol_fallback_font('⌃'));
        assert!(should_use_symbol_fallback_font('⌅'));
        assert!(should_use_symbol_fallback_font('⋮'));
        assert!(should_use_symbol_fallback_font('─'));
        assert!(should_use_symbol_fallback_font('☰'));
        assert!(should_use_symbol_fallback_font('✓'));
        assert!(should_use_symbol_fallback_font('⟂'));
        assert!(should_use_symbol_fallback_font('⮕'));
        assert!(should_use_symbol_fallback_font('⣿'));
        assert!(!should_use_symbol_fallback_font('𝟏'));
        assert!(!should_use_symbol_fallback_font('中'));
        assert!(!should_use_symbol_fallback_font('A'));
    }

    #[test]
    fn math_alphanumeric_symbols_use_math_fallback_font() {
        assert!(should_use_math_symbol_fallback_font('𝟏'));
        assert!(should_use_math_symbol_fallback_font('𝟘'));
        assert!(should_use_math_symbol_fallback_font('𝐀'));
        assert!(!should_use_math_symbol_fallback_font('1'));
        assert!(!should_use_math_symbol_fallback_font('中'));
    }

    #[test]
    fn private_use_symbols_use_nerd_fallback_font() {
        assert!(should_use_nerd_symbol_fallback_font('\u{e0b0}'));
        assert!(should_use_nerd_symbol_fallback_font('\u{f0131}'));
        assert!(!should_use_nerd_symbol_fallback_font('𝟏'));
        assert!(!should_use_nerd_symbol_fallback_font('中'));
        assert!(!should_use_nerd_symbol_fallback_font('A'));
    }

    #[test]
    fn cjk_uses_cjk_fallback_font() {
        assert!(should_use_cjk_fallback_font('中'));
        assert!(should_use_cjk_fallback_font('あ'));
        assert!(!should_use_cjk_fallback_font('⌃'));
        assert!(!should_use_cjk_fallback_font('A'));
    }

    #[test]
    fn symbol_font_is_preferred_for_terminal_symbols() {
        let primary = iced::Font::with_name("Primary");
        let cjk = iced::Font::with_name("Cjk");
        let symbol = iced::Font::with_name("Symbol");
        let math = iced::Font::with_name("Math");
        let nerd = iced::Font::with_name("Nerd");
        let font_for = |ch, italic| {
            terminal_glyph_font(
                ch,
                primary,
                Some(cjk),
                Some(symbol),
                Some(math),
                Some(nerd),
                italic,
            )
        };

        assert_eq!(font_for('⌃', false), symbol);
        assert_eq!(font_for('⋮', false), symbol);
        assert_eq!(font_for('✓', false), symbol);
        assert_eq!(font_for('⣿', false), symbol);
        assert_eq!(font_for('\u{e0b0}', false), nerd);
        assert_eq!(font_for('𝟏', false), math);
        assert_eq!(font_for('中', false), cjk);
        assert_eq!(font_for('A', false), primary);
    }

    #[test]
    fn italic_style_does_not_override_fallback_fonts() {
        let primary = iced::Font::with_name("Primary");
        let cjk = iced::Font::with_name("Cjk");
        let symbol = iced::Font::with_name("Symbol");
        let math = iced::Font::with_name("Math");
        let nerd = iced::Font::with_name("Nerd");
        let italic_primary = iced::Font {
            style: iced::font::Style::Italic,
            ..primary
        };
        let font_for = |ch, italic| {
            terminal_glyph_font(
                ch,
                primary,
                Some(cjk),
                Some(symbol),
                Some(math),
                Some(nerd),
                italic,
            )
        };

        assert_eq!(font_for('中', true), cjk);
        assert_eq!(font_for('⌃', true), symbol);
        assert_eq!(font_for('𝟏', true), math);
        assert_eq!(font_for('\u{e0b0}', true), nerd);
        assert_eq!(font_for('A', true), italic_primary);
    }

    #[test]
    fn background_runs_merge_paint_without_crossing_gaps_wide_cells_or_clips() {
        use crate::terminal::{Color as Ansi, TerminalCell};
        use iced::Color;
        let mut row = vec![TerminalCell::default(); 120];
        let red = Color::from_rgb8(240, 32, 0);
        let blue = Color::from_rgb8(20, 32, 200);
        let runs = |row: &[TerminalCell], range, background| {
            let mut out = Vec::new();
            super::background_runs(
                row,
                range,
                &crate::theme::Theme::default(),
                None,
                red,
                background,
                |a, b, color| out.push((a, b, color)),
            );
            out
        };
        assert!(runs(&row, 0..120, Some(Color::BLACK)).is_empty());
        for cell in &mut row {
            cell.background = Ansi::Rgb(240, 32, 0);
        }
        assert_eq!(runs(&row, 0..120, Some(Color::BLACK)), [(0, 120, red)]);
        row[2].flags.set_wide(true);
        row[3].flags.set_wide_continuation(true);
        row[4].background = Ansi::Default;
        row[5].flags.set_inverse(true);
        row[6].foreground = Ansi::Rgb(20, 32, 200);
        row[6].flags.set_inverse(true);
        row[7].background = Ansi::Rgb(20, 32, 200);
        row[9].background = Ansi::Rgb(0, 0, 0);
        assert_eq!(runs(&row, 9..10, None), [(9, 10, Color::BLACK)]);
        assert!(runs(&row, 4..5, None).is_empty());
        assert_eq!(
            runs(&row, 1..11, Some(Color::BLACK)),
            [
                (1, 4, red),
                (5, 6, red),
                (6, 8, blue),
                (8, 9, red),
                (10, 11, red)
            ]
        );
    }

    #[test]
    fn glyph_runs_require_measured_advance_primary_font_and_ascii() {
        let mut metrics = Metrics::new(10.0, 1.0, 2.0, false);
        let primary = iced::Font::with_name("Primary");
        let fallback = iced::Font::with_name("Fallback");
        let italic_primary = iced::Font {
            style: iced::font::Style::Italic,
            ..primary
        };

        // Heuristic width: nothing batches (today's per-cell behavior).
        assert!(!metrics.mono_advance_exact);
        assert!(!glyph_joins_run(metrics, 'A', primary, primary));

        // Measured width: only primary-font narrow ASCII joins a run.
        metrics.mono_advance_exact = true;
        assert!(glyph_joins_run(metrics, 'A', primary, primary));
        assert!(glyph_joins_run(metrics, '~', primary, primary));
        assert!(!glyph_joins_run(metrics, 'A', fallback, primary));
        assert!(!glyph_joins_run(metrics, 'A', italic_primary, primary));
        assert!(!glyph_joins_run(metrics, '中', primary, primary));
        assert!(!glyph_joins_run(metrics, 'é', primary, primary));
    }

    #[test]
    fn with_font_keeps_a_sane_cell_width_in_any_environment() {
        // On a fontless system the measurement returns None and the metrics
        // keep the heuristic width; on a normal desktop the real advance is
        // adopted. Either way the grid must stay sane.
        let heuristic = Metrics::new(10.0, 1.0, 2.0, false);
        let measured = Metrics::with_font(iced::Font::MONOSPACE, 10.0, 1.0, 2.0, false);
        assert!(measured.cell_w >= 1.0);
        assert_eq!(measured.cell_h, heuristic.cell_h);
        if !measured.mono_advance_exact {
            assert_eq!(measured.cell_w, heuristic.cell_w);
        } else {
            assert!(measured.cell_w >= 3.0 && measured.cell_w <= 10.0);
        }
    }
}

// Four nonoverlapping rectangles cover the complement of an admitted band.
fn stationary_regions(clip: Rectangle, band: Rectangle) -> [Rectangle; 4] {
    [
        Rectangle {
            height: band.y - clip.y,
            ..clip
        },
        Rectangle {
            y: band.y + band.height,
            height: clip.y + clip.height - band.y - band.height,
            ..clip
        },
        Rectangle {
            y: band.y,
            height: band.height,
            width: band.x - clip.x,
            ..clip
        },
        Rectangle {
            x: band.x + band.width,
            y: band.y,
            height: band.height,
            width: clip.x + clip.width - band.x - band.width,
        },
    ]
}

#[cfg(test)]
mod codex_stationary_tests {
    use super::*;
    #[test]
    fn split_motion_paints_each_stationary_pixel_once() {
        let clip = Rectangle {
            x: 10.,
            y: 20.,
            width: 100.,
            height: 200.,
        };
        let band = Rectangle {
            x: 70.,
            y: 40.,
            width: 30.,
            height: 100.,
        };
        let pieces = stationary_regions(clip, band);
        let area: f32 = pieces.iter().map(|r| r.width * r.height).sum();
        assert_eq!(area + band.width * band.height, clip.width * clip.height);
        for (i, a) in pieces.iter().enumerate() {
            assert!(a
                .intersection(&band)
                .is_none_or(|r| r.width * r.height == 0.));
            for b in &pieces[i + 1..] {
                assert!(a.intersection(b).is_none_or(|r| r.width * r.height == 0.));
            }
        }
    }
}

impl<Message> TermWidget<'_, Message> {
    fn paint_canvas_surface<Renderer>(
        &self,
        _tree: &Tree,
        renderer: &mut Renderer,
        bounds: Rectangle,
        cursor: mouse::Cursor,
        (viewport, clip): (&Rectangle, Rectangle),
        override_view: Option<&crate::terminal::ProjectedViewport>,
    ) where
        Renderer: text::Renderer<Font = iced::Font>
            + crate::media_texture::VideoRenderer
            + iced::advanced::image::Renderer<Handle = iced::advanced::image::Handle>,
    {
        let grid = override_view.map(|v| v.row_view()).unwrap_or(self.grid);
        let native_projection = override_view.or(self.native_projection);
        // The link currently under the pointer (brightened only while Ctrl is held).
        let hovered: Option<&crate::link::Link> = self
            .ctrl_hover_active()
            .then(|| {
                cursor
                    .position_over(bounds)
                    .and_then(|position| self.link_at_position(position, bounds))
            })
            .flatten();
        let pad = self.metrics.padding;
        let cw = self.metrics.cell_w;
        let ch = self.metrics.cell_h;
        let ox = bounds.x + pad + self.metrics.block_gutter_width();
        let belongs = |row: usize| {
            self.canvas.dock_start.is_none_or(|dock| {
                // The native dock includes padding before its first row.
                // Its clip therefore begins above the prompt, while its
                // bottom crosses it. History ends exactly at that row.
                !self.canvas.head
                    || (row >= dock) == (clip.y + clip.height > self.row_y(bounds, dock))
            })
        };
        let scrollbar_track_left = block_chrome_right(bounds, self.metrics);
        let default_fg = self
            .dynamic_fg
            .map(|(r, g, b)| Color::from_rgb8(r, g, b))
            .unwrap_or_else(|| self.theme.terminal_foreground());
        let default_bg = self
            .dynamic_bg
            .map(|(r, g, b)| Color::from_rgb8(r, g, b))
            .unwrap_or_else(|| self.theme.terminal_background());

        // The app has already projected retained zones onto visible rows.
        // Collapse those rows once into card slices and reuse the result for
        // background, hover and foreground chrome. This stays O(viewport rows)
        // even when scrollback contains thousands of lines.
        let card_segments: Vec<_> = block_card_segments(&self.blocks)
            .into_iter()
            .filter(|segment| belongs(segment.start_row))
            .collect();
        let grid_top = bounds.y + pad;
        let grid_bottom = grid_top
            + self
                .grid
                .len()
                .saturating_sub(usize::from(self.canvas.head)) as f32
                * ch;
        let hovered_rail_group = cursor
            .position_over(self.canvas_content_bounds(bounds))
            .and_then(|position| {
                let over_grid = position.y >= grid_top && position.y < grid_bottom;
                let row = self.cell_at(position, bounds).1;
                let block = self.blocks.get(row)?;
                let hit = unified_left_rail_hit(
                    self.terminal_mode,
                    position,
                    bounds,
                    ox,
                    over_grid,
                    block.selectable,
                    block.collapsed_summary.is_some(),
                    self.app_wheel_reporting,
                );
                hit.then_some(block.card_group).flatten()
            });
        let hovered_card = hovered_rail_group.or_else(|| {
            cursor
                .position_over(self.canvas_content_bounds(bounds))
                .and_then(|position| {
                    let row = self.cell_at(position, bounds).1;
                    let group = self
                        .blocks
                        .get(row)
                        .filter(|row| row.selectable)?
                        .card_group?;
                    let segment = card_segments
                        .iter()
                        .find(|segment| segment.group == group)?;
                    let geometry = self.card_geometry(bounds, *segment);
                    block_card_hover_contains(bounds, geometry.body, position.x, position.y)
                        .then_some(group)
                })
        });
        let block_accent = Theme::rgb_to_color32(self.theme.tabbar.active_border);

        // Card backdrops sit below every terminal background, glyph and Kitty
        // image. Explicit cell backgrounds therefore keep exact terminal
        // semantics, while default cells reveal the light theme-relative tint.
        for segment in &card_segments {
            if self.terminal_mode == crate::config::TerminalMode::Unified {
                let top_y = self.row_y(bounds, segment.start_row);
                let bottom_y = self.row_y(bounds, segment.end_row) + ch;
                let row_bounds = Rectangle {
                    x: ox.min(bounds.x + bounds.width),
                    y: top_y,
                    width: (scrollbar_track_left - 4.0 - ox).max(0.0),
                    height: (bottom_y - top_y).max(0.0),
                };
                if row_bounds.width <= 0.0 || row_bounds.height <= 0.0 {
                    continue;
                }
                let stripe = segment.stripe.unwrap_or(block_accent);
                let hovered = hovered_card == Some(segment.group);
                let fill = if segment.selection_active {
                    alpha(block_accent, 0.14 * self.opacity)
                } else if segment.selected {
                    alpha(block_accent, 0.08 * self.opacity)
                } else if segment.kind == BlockCardKind::Failed {
                    alpha(stripe, 0.08 * self.opacity)
                } else if hovered && segment.kind != BlockCardKind::Active {
                    alpha(default_fg, 0.045 * self.opacity)
                } else {
                    Color::TRANSPARENT
                };
                if fill.a > 0.0 {
                    renderer.fill_quad(solid_quad(row_bounds), Background::Color(fill));
                }
                continue;
            }
            let geometry = self.card_geometry(bounds, *segment);
            if geometry.body.width <= 0.0 || geometry.body.height <= 0.0 {
                continue;
            }
            let mut visual = block_card_visual(
                *segment,
                default_fg,
                block_accent,
                hovered_card == Some(segment.group),
                self.opacity,
            );
            if let Some(chat) = self
                .chat_rows
                .get(segment.start_row)
                .filter(|_| self.terminal_mode == crate::config::TerminalMode::Chat)
            {
                visual = chat_card_visual(
                    chat.role,
                    *segment,
                    default_fg,
                    block_accent,
                    hovered_card == Some(segment.group),
                    self.opacity,
                );
            }
            if self.terminal_mode == crate::config::TerminalMode::Block
                && segment.kind == BlockCardKind::Finished
                && !segment.selected
                && !segment.selection_active
                && hovered_card != Some(segment.group)
            {
                visual.background = Color::TRANSPARENT;
                visual.border = alpha(default_fg, 0.18);
                visual.border_width = 1.0;
            }
            if self.shared_shell
                && (self
                    .chat_rows
                    .get(segment.start_row)
                    .is_some_and(|row| row.role == crate::chat_mode::ChatRole::Composer)
                    || (self.terminal_mode == crate::config::TerminalMode::Block
                        && segment.kind == BlockCardKind::Active))
            {
                visual.background = Color::TRANSPARENT;
                visual.border = Color::TRANSPARENT;
                visual.border_width = 0.0;
            }
            renderer.fill_quad(
                Quad {
                    bounds: geometry.body,
                    border: Border {
                        color: Color::TRANSPARENT,
                        width: 0.0,
                        radius: geometry.radius,
                    },
                    shadow: block_card_shadow(*segment, visual.shadow),
                    snap: true,
                },
                Background::Color(visual.background),
            );
        }

        // Only the Ctrl-hover target contributes ink. Resolve wrapped pieces
        // once per frame, keeping normal redraws independent of the link count.
        let mut hint_rows = Vec::new();
        if let Some(target) = hovered {
            hint_rows.resize(grid.len(), None);
            for link in self.links.iter().filter(|link| target.same_reference(link)) {
                if let Some(span) = hint_rows.get_mut(link.line) {
                    *span = Some(link.col_start..link.col_end);
                }
            }
        }

        let mut remaining_matches = self.search_matches.as_slice();
        for (row_idx, row) in grid.iter().enumerate() {
            let y = self.row_y(bounds, row_idx);
            if !belongs(row_idx) || y + ch <= clip.y || y >= clip.y + clip.height {
                continue;
            }
            let visible_columns = clipped_cell_range(ox, cw, row.len(), clip.x, clip.width);

            background_runs(
                row,
                visible_columns.clone(),
                self.theme,
                self.dynamic_palette,
                default_fg,
                (!self.wallpaper).then_some(default_bg),
                |left, right, color| {
                    renderer.fill_quad(
                        solid_quad(Rectangle {
                            x: ox + left as f32 * cw,
                            y,
                            width: cw * (right - left) as f32,
                            height: ch,
                        }),
                        Background::Color(color),
                    );
                },
            );

            // A legacy separator is only needed for non-card chrome. Card
            // boundaries are drawn once per contiguous segment below.
            if let Some(block) = self.blocks.get(row_idx) {
                let text_right = bounds.x + bounds.width - pad - SCROLLBAR_WIDTH;
                if block.separator && block.card_group.is_none() {
                    renderer.fill_quad(
                        solid_quad(Rectangle {
                            x: ox,
                            y,
                            width: (text_right - ox).max(0.0),
                            height: 1.0,
                        }),
                        Background::Color(Color {
                            a: 0.15,
                            ..self.theme.terminal_foreground()
                        }),
                    );
                }
            }

            // Selection highlight (semi-transparent overlay).
            if let Some(Some((sc, ec))) = self.selection.get(row_idx) {
                let last = row.len().saturating_sub(1);
                let start = (*sc).min(last);
                let end = (*ec).min(last);
                if end >= start {
                    let x = ox + start as f32 * cw;
                    let width = (end - start + 1) as f32 * cw;
                    renderer.fill_quad(
                        solid_quad(Rectangle {
                            x,
                            y,
                            width,
                            height: ch,
                        }),
                        Background::Color(self.theme.selection_color()),
                    );
                }
            }

            // Search match highlights (semi-transparent overlay).
            if !remaining_matches.is_empty() {
                let hits = take_search_row(&mut remaining_matches, row_idx);
                search_highlight_runs(hits, self.current_match, |start, end, active| {
                    let end = end.min(row.len());
                    if start >= end {
                        return;
                    }
                    let color = if active {
                        self.theme.search_current_color()
                    } else {
                        self.theme.search_match_color()
                    };
                    renderer.fill_quad(
                        solid_quad(Rectangle {
                            x: ox + start as f32 * cw,
                            y,
                            width: (end - start) as f32 * cw,
                            height: ch,
                        }),
                        Background::Color(color),
                    );
                });
            }

            // Glyphs + decorations. When `cell_w` is the primary font's
            // measured advance (`Metrics::with_font`), consecutive same-font/
            // same-fg narrow ASCII glyphs shape as one run that lands exactly
            // on the grid; everything else stays one cell per fill_text. With
            // the heuristic width a font's real advance can differ slightly
            // from `cell_w`; shaping multiple cells together would accumulate
            // that difference and make later glyphs drift away from the grid.
            let font = self.mono;
            let font_size = self.metrics.font_size;
            // Cells covered by the active selection draw their glyphs in the
            // selection foreground color so text stays legible over the overlay.
            let sel_range = self.selection.get(row_idx).copied().flatten();
            let hint = hint_rows.get(row_idx).and_then(Option::as_ref);
            // Snap a continuous link underline once per color run. Compare
            // cell boundaries so gaps (including concealed cells) break it.
            let mut link_run = None;
            let emit_underline = |renderer: &mut Renderer, x, dy: f32, width, color| {
                renderer.fill_quad(
                    solid_quad(Rectangle {
                        x,
                        y: y + ch - 2.0 + dy,
                        width,
                        height: 1.0,
                    }),
                    Background::Color(color),
                );
            };
            let emit_link =
                |renderer: &mut Renderer, (left, right, color): (usize, usize, Color)| {
                    emit_underline(
                        renderer,
                        ox + left as f32 * cw,
                        0.0,
                        (right - left) as f32 * cw,
                        color,
                    );
                };
            let mut run_text = String::new();
            let mut run_len: usize = 0;
            let mut run_fg = Color::TRANSPARENT;
            let mut run_start = 0usize;
            let mut run_font = font;
            let emit_run = |renderer: &mut Renderer,
                            text: &mut String,
                            len: &mut usize,
                            start: usize,
                            fg: Color,
                            run_font: iced::Font| {
                if *len == 0 {
                    return;
                }
                let rx = ox + start as f32 * cw;
                let content = std::mem::take(text);
                let shaping = glyph_shaping(&content);
                renderer.fill_text(
                    Text {
                        content,
                        bounds: Size::new(run_layout_width(cw, *len), ch),
                        size: Pixels(font_size),
                        line_height: text::LineHeight::Absolute(Pixels(ch)),
                        font: run_font,
                        align_x: text::Alignment::Left,
                        align_y: iced::alignment::Vertical::Center,
                        shaping,
                        wrapping: text::Wrapping::None,
                    },
                    Point::new(rx, y + ch / 2.0),
                    fg,
                    clip,
                );
                *len = 0;
            };

            for (col_idx, cell) in row
                .iter()
                .enumerate()
                .take(visible_columns.end)
                .skip(visible_columns.start)
            {
                if cell.flags.wide_continuation() {
                    continue;
                }
                let glyph = cell.character;
                let cluster =
                    native_projection.and_then(|view| view.native_cluster_text(row_idx, col_idx));
                let concealed = cell.flags.concealed();
                let printable = (glyph != ' ' || cluster.is_some())
                    && glyph != '\0'
                    && (self.blink_on || !cell.flags.blink())
                    && !concealed;
                let hinted = hint.is_some_and(|span| span.contains(&col_idx));

                // Backgrounds and selection are already painted. Blank cells
                // still terminate a shaped run, and may carry decorations.
                if concealed
                    || (!printable
                        && !hinted
                        && cell.flags.underline() == UnderlineStyle::None
                        && !cell.flags.strikethrough()
                        && !cell.flags.overline())
                {
                    if run_len != 0 {
                        emit_run(
                            renderer,
                            &mut run_text,
                            &mut run_len,
                            run_start,
                            run_fg,
                            run_font,
                        );
                    }
                    continue;
                }
                let is_wide = cell.flags.wide();
                let span = if is_wide { 2.0 } else { 1.0 };
                let x = ox + col_idx as f32 * cw;
                let mut fg = if cell.foreground == crate::terminal::Color::Default {
                    if self.blocks.get(row_idx).is_some_and(|block| {
                        block.selectable
                            && block.native_header.is_none()
                            && col_idx < block.header_end_col
                    }) {
                        block_accent
                    } else {
                        default_fg
                    }
                } else {
                    resolve_fg_with_palette(
                        cell.foreground,
                        self.theme,
                        self.dynamic_palette,
                        cell.flags.bold(),
                        cell.flags.dim(),
                    )
                };
                if cell.flags.inverse() {
                    fg = if cell.background == crate::terminal::Color::Default {
                        default_bg
                    } else {
                        resolve_bg_with_palette(cell.background, self.theme, self.dynamic_palette)
                    };
                }
                let selected = sel_range.is_some_and(|(sc, ec)| col_idx >= sc && col_idx <= ec);
                if selected {
                    fg = self.theme.selection_fg_color();
                }
                let glyph_font = terminal_glyph_font(
                    glyph,
                    font,
                    self.cjk_mono,
                    self.symbol_mono,
                    self.math_symbol,
                    self.nerd_symbol,
                    cell.flags.italic(),
                );
                if hinted {
                    fg = hovered_link_color();
                }

                let emoji =
                    jterm_engine::native_graphemes::prefers_emoji_font(glyph, cluster, is_wide);
                let mut scalar = [0; 4];
                let cluster = match cluster {
                    None if emoji => Some(&*glyph.encode_utf8(&mut scalar)),
                    other => other,
                };
                if let Some(cluster) = cluster.filter(|_| printable) {
                    emit_run(
                        renderer,
                        &mut run_text,
                        &mut run_len,
                        run_start,
                        run_fg,
                        run_font,
                    );
                    // One advanced-shaped unit at its authoritative head; no
                    // tail emission, run batching, or shaper-driven cell advance.
                    // Clip overhang to its fixed one/two-cell ownership span.
                    let cell_bounds = Rectangle {
                        x,
                        y,
                        width: cw * span,
                        height: ch,
                    };
                    if let Some(cluster_clip) = clip.intersection(&cell_bounds) {
                        renderer.fill_text(
                            Text {
                                content: cluster.to_owned(),
                                bounds: Size::new(cw * span, ch),
                                size: Pixels(font_size),
                                line_height: text::LineHeight::Absolute(Pixels(ch)),
                                font: if emoji {
                                    iced::Font::with_name("Noto Color Emoji")
                                } else {
                                    glyph_font
                                },
                                align_x: if is_wide {
                                    text::Alignment::Center
                                } else {
                                    text::Alignment::Left
                                },
                                align_y: iced::alignment::Vertical::Center,
                                shaping: text::Shaping::Advanced,
                                wrapping: text::Wrapping::None,
                            },
                            Point::new(if is_wide { x + cw * span / 2.0 } else { x }, y + ch / 2.0),
                            fg,
                            cluster_clip,
                        );
                    }
                } else if printable && !is_wide {
                    if glyph_joins_run(self.metrics, glyph, glyph_font, font) {
                        // Accumulate into the pending run; flush at any fg or
                        // column-continuity boundary. The font boundary is
                        // covered by `glyph_joins_run` itself.
                        if run_len != 0 && (fg != run_fg || col_idx != run_start + run_len) {
                            emit_run(
                                renderer,
                                &mut run_text,
                                &mut run_len,
                                run_start,
                                run_fg,
                                run_font,
                            );
                        }
                        if run_len == 0 {
                            run_start = col_idx;
                            run_fg = fg;
                            run_font = glyph_font;
                        }
                        run_text.push(glyph);
                        run_len += 1;
                    } else {
                        // Fallback fonts, italics and non-ASCII cells keep
                        // per-cell emission: flush any pending batch, then
                        // draw this cell as a one-cell run exactly as before.
                        emit_run(
                            renderer,
                            &mut run_text,
                            &mut run_len,
                            run_start,
                            run_fg,
                            run_font,
                        );
                        run_start = col_idx;
                        run_fg = fg;
                        run_font = glyph_font;
                        run_text.push(glyph);
                        run_len += 1;
                        emit_run(
                            renderer,
                            &mut run_text,
                            &mut run_len,
                            run_start,
                            run_fg,
                            run_font,
                        );
                    }
                } else {
                    // Spaces and wide glyphs end any pending run; wide glyphs are
                    // drawn individually, centered over their two-cell span.
                    emit_run(
                        renderer,
                        &mut run_text,
                        &mut run_len,
                        run_start,
                        run_fg,
                        run_font,
                    );
                    if printable {
                        let content = glyph.to_string();
                        let shaping = glyph_shaping(&content);
                        renderer.fill_text(
                            Text {
                                content,
                                bounds: Size::new(cw * span, ch),
                                size: Pixels(font_size),
                                line_height: text::LineHeight::Absolute(Pixels(ch)),
                                font: glyph_font,
                                align_x: text::Alignment::Center,
                                align_y: iced::alignment::Vertical::Center,
                                shaping,
                                wrapping: text::Wrapping::None,
                            },
                            Point::new(x + cw * span / 2.0, y + ch / 2.0),
                            fg,
                            clip,
                        );
                    }
                }

                let underline = cell.flags.underline();
                if hinted && underline == UnderlineStyle::None {
                    let end = col_idx + if is_wide { 2 } else { 1 };
                    match &mut link_run {
                        Some((_, right, color)) if *right == col_idx && *color == fg => {
                            *right = end;
                        }
                        run => {
                            if let Some(previous) = run.replace((col_idx, end, fg)) {
                                emit_link(renderer, previous);
                            }
                        }
                    }
                }
                crate::underline::segments(underline, cw * span, is_wide, |offset, dy, width| {
                    emit_underline(renderer, x + offset, dy, width, fg);
                });
                if cell.flags.strikethrough() {
                    renderer.fill_quad(
                        solid_quad(Rectangle {
                            x,
                            y: y + ch * 0.5,
                            width: cw * span,
                            height: 1.0,
                        }),
                        Background::Color(fg),
                    );
                }
                if cell.flags.overline() {
                    renderer.fill_quad(
                        solid_quad(Rectangle {
                            x,
                            y: y + 1.0,
                            width: cw * span,
                            height: 1.0,
                        }),
                        Background::Color(fg),
                    );
                }
            }
            if let Some(run) = link_run {
                emit_link(renderer, run);
            }
            // Flush any run that reached the end of the row.
            emit_run(
                renderer,
                &mut run_text,
                &mut run_len,
                run_start,
                run_fg,
                run_font,
            );

            if let Some(summary) = self
                .blocks
                .get(row_idx)
                .and_then(|block| block.collapsed_summary)
            {
                let mut content = format!(
                    "▸ {} output rows hidden — click to expand",
                    summary.hidden_display_rows
                );
                if let Some(block) = self
                    .blocks
                    .get(row_idx)
                    .filter(|block| !block.output_preview.is_empty())
                {
                    content.push_str("  Preview: ");
                    content.push_str(&block.output_preview);
                }
                let text_left = ox + cw * 0.75;
                let text_right = scrollbar_track_left - 8.0;
                if let Some(label_clip) = summary_label_clip(clip, text_left, text_right) {
                    let summary_hovered = cursor
                        .position_over(self.canvas_content_bounds(bounds))
                        .is_some_and(|position| self.cell_at(position, bounds).1 == row_idx);
                    let pill_x = (ox + cw * 0.35).min(text_right);
                    let est_w = (content.chars().count() as f32 * cw + cw * 0.9)
                        .min((text_right - pill_x).max(0.0));
                    if est_w > 4.0 && ch > 4.0 {
                        renderer.fill_quad(
                            Quad {
                                bounds: Rectangle {
                                    x: pill_x,
                                    y: y + 1.0,
                                    width: est_w,
                                    height: (ch - 2.0).max(2.0),
                                },
                                border: Border {
                                    color: alpha(
                                        block_accent,
                                        if summary_hovered { 0.68 } else { 0.38 },
                                    ),
                                    width: 1.0,
                                    radius: 4.0.into(),
                                },
                                shadow: Shadow::default(),
                                snap: true,
                            },
                            Background::Color(alpha(
                                block_accent,
                                if summary_hovered { 0.22 } else { 0.11 },
                            )),
                        );
                    }
                    renderer.fill_text(
                        Text {
                            content,
                            bounds: Size::new(f32::INFINITY, ch),
                            size: Pixels(font_size),
                            line_height: text::LineHeight::Absolute(Pixels(ch)),
                            font,
                            align_x: text::Alignment::Left,
                            align_y: iced::alignment::Vertical::Center,
                            shaping: text::Shaping::Advanced,
                            wrapping: text::Wrapping::None,
                        },
                        Point::new(text_left, y + ch / 2.0),
                        Color {
                            a: if summary_hovered { 0.98 } else { 0.86 },
                            ..default_fg
                        },
                        label_clip,
                    );
                }
            }
        }

        if let Some(rect) = self.chat_submit_geometry(bounds, &clip) {
            renderer.fill_quad(
                Quad {
                    bounds: rect,
                    border: Border {
                        radius: (rect.height / 2.0).into(),
                        ..Border::default()
                    },
                    shadow: Shadow::default(),
                    snap: true,
                },
                Background::Color(alpha(
                    block_accent,
                    if self.on_chat_submit.is_some() {
                        0.85
                    } else {
                        0.25
                    },
                )),
            );
            chrome_text(
                renderer,
                "↑",
                Rectangle {
                    x: rect.x + rect.width * 0.22,
                    width: rect.width * 0.7,
                    ..rect
                },
                self.mono,
                self.metrics.font_size,
                default_fg,
                clip,
            );
            chrome_text(
                renderer,
                if self.on_chat_submit.is_some() {
                    "shell · Enter"
                } else {
                    "keyboard · Enter"
                },
                Rectangle {
                    x: ox + 6.0,
                    y: rect.y - 1.0,
                    width: (rect.x - ox - 18.0).max(0.0),
                    height: ch,
                },
                self.mono,
                self.metrics.font_size,
                alpha(default_fg, 0.45),
                clip,
            );
        }

        // Kitty graphics: paint each placement (already z-sorted) as a texture
        // stretched into its cell span. Block UI chrome and the cursor follow,
        // so images cannot hide selection/bookmark affordances or the caret.
        for im in &self.images {
            if !belongs(im.row) {
                continue;
            }
            let (image, rect) = im.raster(ox, self.row_y(bounds, im.row), Size::new(cw, ch));
            if let Some(stream) = &im.stream {
                if renderer.draw_video(&im.handle, rect, clip, stream) {
                    continue;
                }
                if rect.intersection(&clip).is_some() {
                    renderer.draw_image(image, rect, clip);
                    stream.drawn();
                }
            } else {
                renderer.draw_image(image, rect, clip);
            }
        }

        // Borders and outcome stripes remain above images so the command-card
        // state cannot disappear under a terminal graphic. They are still
        // batched per visible card, not repeated for every row.
        for segment in &card_segments {
            if self.terminal_mode == crate::config::TerminalMode::Unified {
                let top_y = self.row_y(bounds, segment.start_row);
                let bottom_y = self.row_y(bounds, segment.end_row) + ch;
                let row_w = (scrollbar_track_left - 4.0 - ox).max(0.0);
                let row_h = (bottom_y - top_y).max(0.0);
                if row_w <= 0.0 || row_h <= 0.0 {
                    continue;
                }
                let stripe = segment.stripe.unwrap_or(block_accent);
                let hovered = hovered_card == Some(segment.group);
                let rail_hovered = hovered_rail_group == Some(segment.group);
                let frame = unified_zone_frame_visual(
                    *segment,
                    hovered,
                    rail_hovered,
                    default_fg,
                    block_accent,
                    stripe,
                );
                let rail_x = (ox - frame.rail_width - 2.0).max(bounds.x + 1.0);
                let rail_rect = Rectangle {
                    x: rail_x,
                    y: top_y + 1.0,
                    width: frame.rail_width.min((ox - rail_x).max(0.0)),
                    height: (row_h - 2.0).max(1.0),
                };
                if rail_hovered && ox > bounds.x {
                    renderer.fill_quad(
                        solid_quad(Rectangle {
                            x: bounds.x,
                            y: top_y,
                            width: (ox - bounds.x).max(0.0),
                            height: row_h,
                        }),
                        Background::Color(alpha(frame.rail_color, 0.16 * self.opacity)),
                    );
                }
                if rail_rect.width > 0.0 {
                    renderer.fill_quad(
                        Quad {
                            bounds: rail_rect,
                            border: Border {
                                color: Color::TRANSPARENT,
                                width: 0.0,
                                radius: 1.5.into(),
                            },
                            shadow: Shadow::default(),
                            snap: true,
                        },
                        Background::Color(alpha(frame.rail_color, frame.rail_alpha)),
                    );
                }
                if segment.selection_active && segment.kind == BlockCardKind::Failed {
                    let err_x = (rail_rect.x + rail_rect.width).min(ox);
                    if ox > err_x {
                        renderer.fill_quad(
                            solid_quad(Rectangle {
                                x: err_x,
                                y: top_y + 1.0,
                                width: 1.5_f32.min(ox - err_x),
                                height: (row_h - 2.0).max(1.0),
                            }),
                            Background::Color(alpha(stripe, 0.92)),
                        );
                    }
                }
                if let Some(top_color) = frame.top_hairline {
                    renderer.fill_quad(
                        solid_quad(Rectangle {
                            x: ox,
                            y: top_y,
                            width: row_w,
                            height: 1.0,
                        }),
                        Background::Color(top_color),
                    );
                }
                if let Some(bottom_color) = frame.bottom_hairline {
                    renderer.fill_quad(
                        solid_quad(Rectangle {
                            x: ox,
                            y: (bottom_y - 1.0).max(top_y),
                            width: row_w,
                            height: 1.0,
                        }),
                        Background::Color(bottom_color),
                    );
                }
                continue;
            }
            let geometry = self.card_geometry(bounds, *segment);
            if geometry.body.width <= 0.0 || geometry.body.height <= 0.0 {
                continue;
            }
            let stripe = segment.stripe.unwrap_or(block_accent);
            let mut visual = block_card_visual(
                *segment,
                default_fg,
                block_accent,
                hovered_card == Some(segment.group),
                self.opacity,
            );
            if let Some(chat) = self
                .chat_rows
                .get(segment.start_row)
                .filter(|_| self.terminal_mode == crate::config::TerminalMode::Chat)
            {
                visual = chat_card_visual(
                    chat.role,
                    *segment,
                    default_fg,
                    block_accent,
                    hovered_card == Some(segment.group),
                    self.opacity,
                );
            }
            if self.terminal_mode == crate::config::TerminalMode::Block
                && segment.kind == BlockCardKind::Finished
                && !segment.selected
                && !segment.selection_active
                && hovered_card != Some(segment.group)
            {
                visual.background = Color::TRANSPARENT;
                visual.border = alpha(default_fg, 0.18);
                visual.border_width = 1.0;
            }
            if self.shared_shell
                && (self
                    .chat_rows
                    .get(segment.start_row)
                    .is_some_and(|row| row.role == crate::chat_mode::ChatRole::Composer)
                    || (self.terminal_mode == crate::config::TerminalMode::Block
                        && segment.kind == BlockCardKind::Active))
            {
                visual.background = Color::TRANSPARENT;
                visual.border = Color::TRANSPARENT;
                visual.border_width = 0.0;
            }
            if segment.real_top && segment.real_bottom {
                renderer.fill_quad(
                    Quad {
                        bounds: geometry.body,
                        border: Border {
                            color: visual.border,
                            width: visual.border_width,
                            radius: geometry.radius,
                        },
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    Background::Color(Color::TRANSPARENT),
                );
            } else {
                for edge in clipped_block_card_border_bounds(
                    geometry.body,
                    segment.real_top,
                    segment.real_bottom,
                    visual.border_width,
                )
                .into_iter()
                .flatten()
                {
                    renderer.fill_quad(solid_quad(edge), Background::Color(visual.border));
                }
            }

            let requested_width = if segment.stripe_strong {
                BLOCK_STRIPE_SELECTED_WIDTH
            } else {
                BLOCK_STRIPE_WIDTH
            };
            let stripe_bounds =
                block_card_stripe_bounds(bounds, geometry.body, requested_width, ox);
            if self.chat_rows.is_empty() && stripe_bounds.width > 0.0 {
                renderer.fill_quad(
                    Quad {
                        bounds: stripe_bounds,
                        border: Border {
                            color: Color::TRANSPARENT,
                            width: 0.0,
                            radius: border::Radius {
                                top_left: geometry.radius.top_left,
                                top_right: 0.0,
                                bottom_right: 0.0,
                                bottom_left: geometry.radius.bottom_left,
                            },
                        },
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    Background::Color(alpha(stripe, if segment.stripe_strong { 1.0 } else { 0.7 })),
                );
            }
        }

        // Rich production Shell role headers are synthetic host rows in the
        // existing projection. Native output cells, selection, links, search,
        // images, reading anchors and fractional scroll remain unchanged.
        for (row, chat) in self.chat_rows.iter().enumerate() {
            if !chat.role_header || !belongs(row) {
                continue;
            }
            let y = self.row_y(bounds, row);
            let sans = iced::Font::with_name(jterm_core::reference_shell::FONT_SANS);
            renderer.fill_quad(
                Quad {
                    bounds: Rectangle {
                        x: ox,
                        y: y + 2.0,
                        width: 18.0,
                        height: 18.0,
                    },
                    border: Border {
                        radius: 5.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Background::Color(Theme::rgb_to_color32(
                    jterm_core::reference_shell::color::ACCENT_PALE,
                )),
            );
            chrome_text(
                renderer,
                "SH",
                Rectangle {
                    x: ox + 3.0,
                    y: y + 2.0,
                    width: 14.0,
                    height: 18.0,
                },
                sans,
                8.0,
                block_accent,
                clip,
            );
            chrome_text(
                renderer,
                "Shell",
                Rectangle {
                    x: ox + 27.0,
                    y: y + 2.0,
                    width: 42.0,
                    height: 18.0,
                },
                iced::Font {
                    weight: iced::font::Weight::Bold,
                    ..sans
                },
                12.0,
                default_fg,
                clip,
            );
            chrome_text(
                renderer,
                "·  Terminal output",
                Rectangle {
                    x: ox + 71.0,
                    y: y + 2.0,
                    width: 150.0,
                    height: 18.0,
                },
                sans,
                9.0,
                alpha(default_fg, 0.55),
                clip,
            );
        }

        // Block-mode UI chrome (per-row, precomputed by the app) sits above
        // glyphs/images. The badge only occupies cells verified blank, so its
        // text never collides with terminal text.
        for (row_idx, block) in self.blocks.iter().enumerate() {
            if !belongs(row_idx) {
                continue;
            }
            let y = self.row_y(bounds, row_idx);
            let text_right = bounds.x + bounds.width - pad - SCROLLBAR_WIDTH;

            let unified_mode = self.terminal_mode == crate::config::TerminalMode::Unified;
            if block.bookmarked {
                let marker = self.theme.ansi_color(3);
                let notch = block_bookmark_notch_bounds(
                    self.terminal_mode,
                    bounds,
                    y,
                    ox,
                    self.metrics,
                    block,
                );
                let notch_radius = if unified_mode {
                    (notch.width.min(notch.height) * 0.5).max(1.0)
                } else {
                    1.5
                };
                let halo_border = if unified_mode && notch.width >= 4.0 {
                    Border {
                        color: alpha(default_bg, 0.78),
                        width: 0.75,
                        radius: notch_radius.into(),
                    }
                } else {
                    Border {
                        color: Color::TRANSPARENT,
                        width: 0.0,
                        radius: notch_radius.into(),
                    }
                };
                renderer.fill_quad(
                    Quad {
                        bounds: notch,
                        border: halo_border,
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    Background::Color(Color { a: 0.96, ..marker }),
                );
            }
            if let Some((badge, color)) = &block.badge {
                let badge_w = badge.chars().count() as f32 * cw;
                let card_inset = if self.block_compact {
                    BLOCK_CARD_COMPACT_INSET
                } else {
                    BLOCK_CARD_INSET
                };
                let mut right = text_right - card_inset - 4.0;
                if block.actions {
                    let (copy, more, badge_right) =
                        block_action_geometry(text_right, card_inset, y, cw, ch);
                    right = badge_right;
                    let hover = cursor.position_over(bounds);
                    let card_hot = block.card_selected
                        || block.card_selection_active
                        || (block.card_group.is_some() && hovered_card == block.card_group);
                    let action_visual = |rect: Rectangle| {
                        let hot = hover.is_some_and(|point| rect.contains(point));
                        block_action_button_visual(
                            unified_mode,
                            hot,
                            card_hot,
                            rect.height,
                            default_fg,
                            default_bg,
                            block_accent,
                        )
                    };
                    let copy_visual = action_visual(copy);
                    let more_visual = action_visual(more);
                    for (rect, visual) in [(copy, copy_visual), (more, more_visual)] {
                        if let Some(bg_fill) = visual.background {
                            renderer.fill_quad(
                                Quad {
                                    bounds: rect,
                                    border: Border {
                                        color: visual.border_color,
                                        width: visual.border_width,
                                        radius: visual.radius.into(),
                                    },
                                    shadow: Shadow::default(),
                                    snap: true,
                                },
                                Background::Color(bg_fill),
                            );
                        }
                    }
                    // Copy: two overlapping rounded squares.
                    let unit = (copy.width * 0.42).max(4.0);
                    for (dx, dy) in [(0.30, 0.18), (0.16, 0.36)] {
                        renderer.fill_quad(
                            Quad {
                                bounds: Rectangle {
                                    x: copy.x + copy.width * dx,
                                    y: copy.y + copy.height * dy,
                                    width: unit,
                                    height: unit,
                                },
                                border: Border {
                                    color: copy_visual.ink,
                                    width: 1.2,
                                    radius: 1.5.into(),
                                },
                                shadow: Shadow::default(),
                                snap: true,
                            },
                            Background::Color(Color::TRANSPARENT),
                        );
                    }
                    // Menu: three dots.
                    let dot = (more.width * 0.14).max(2.0);
                    for index in 0..3 {
                        renderer.fill_quad(
                            Quad {
                                bounds: Rectangle {
                                    x: more.x + more.width * (0.22 + 0.28 * index as f32)
                                        - dot / 2.0,
                                    y: more.y + (more.height - dot) / 2.0,
                                    width: dot,
                                    height: dot,
                                },
                                border: Border {
                                    color: Color::TRANSPARENT,
                                    width: 0.0,
                                    radius: (dot / 2.0).into(),
                                },
                                shadow: Shadow::default(),
                                snap: true,
                            },
                            Background::Color(more_visual.ink),
                        );
                    }
                }
                let unified_badge = unified_mode;
                renderer.fill_quad(
                    Quad {
                        bounds: Rectangle {
                            x: right - badge_w - 8.0,
                            y: y + 1.0,
                            width: badge_w + 8.0,
                            height: ch - 2.0,
                        },
                        border: Border {
                            color: if unified_badge {
                                alpha(*color, 0.48)
                            } else {
                                Color::TRANSPARENT
                            },
                            width: if unified_badge { 1.0 } else { 0.0 },
                            radius: (if unified_badge {
                                (ch - 2.0) * 0.5
                            } else {
                                (ch - 2.0) / 3.0
                            })
                            .into(),
                        },
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    Background::Color(Color {
                        a: if unified_badge { 0.16 } else { 0.12 },
                        ..*color
                    }),
                );
                let shaping = glyph_shaping(badge);
                renderer.fill_text(
                    Text {
                        content: badge.clone(),
                        bounds: Size::new(badge_w + 8.0, ch),
                        size: Pixels(self.metrics.font_size),
                        line_height: text::LineHeight::Absolute(Pixels(ch)),
                        font: self.mono,
                        align_x: text::Alignment::Right,
                        align_y: iced::alignment::Vertical::Center,
                        shaping,
                        wrapping: text::Wrapping::None,
                    },
                    Point::new(right - 4.0, y + ch / 2.0),
                    *color,
                    clip,
                );
            }
        }

        // Native header/status chrome has no raw-cell provenance. It is never
        // part of terminal selection, output exports, links, IME, or app reports.
        for (row_index, block) in self.blocks.iter().enumerate() {
            if !belongs(row_index) {
                continue;
            }
            let y = self.row_y(bounds, row_index);
            if let Some(header) = &block.native_header {
                let area = Rectangle {
                    x: bounds.x + BLOCK_CARD_INSET,
                    y,
                    width: (scrollbar_track_left - bounds.x - 2.0 * BLOCK_CARD_INSET).max(0.0),
                    height: ch,
                };
                renderer.fill_quad(
                    solid_quad(area),
                    Background::Color(alpha(default_fg, 0.035)),
                );
                let controls = 6.0 * cw;
                let status_color = block.stripe.unwrap_or(block_accent);
                let badge = Rectangle {
                    x: area.x + 8.0,
                    y: area.y + 2.0,
                    width: (ch - 4.0).max(0.0),
                    height: (ch - 4.0).max(0.0),
                };
                renderer.fill_quad(
                    Quad {
                        bounds: badge,
                        border: Border {
                            radius: (ch / 2.0).into(),
                            ..Border::default()
                        },
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    Background::Color(alpha(status_color, 0.12)),
                );
                chrome_text(
                    renderer,
                    header.status,
                    Rectangle {
                        x: badge.x + 3.0,
                        ..badge
                    },
                    self.mono,
                    self.metrics.font_size * 0.72,
                    status_color,
                    clip,
                );
                chrome_text(
                    renderer,
                    &header.label,
                    Rectangle {
                        x: area.x + ch + 10.0,
                        width: (area.width - controls - ch - 18.0).max(0.0),
                        ..area
                    },
                    self.mono,
                    self.metrics.font_size,
                    alpha(default_fg, 0.6),
                    clip,
                );
                chrome_text(
                    renderer,
                    "⋮",
                    Rectangle {
                        x: scrollbar_track_left - 6.0 * cw,
                        width: 3.0 * cw,
                        ..area
                    },
                    self.mono,
                    self.metrics.font_size,
                    alpha(default_fg, 0.5),
                    clip,
                );
                chrome_text(
                    renderer,
                    if header.collapsed { "▸" } else { "▾" },
                    Rectangle {
                        x: scrollbar_track_left - 3.0 * cw,
                        width: 2.0 * cw,
                        ..area
                    },
                    self.mono,
                    self.metrics.font_size,
                    alpha(default_fg, 0.5),
                    clip,
                );
            }
            if let (Some((_, rows)), Some(presentation)) =
                (block.organism_status, self.organism_status.as_ref())
            {
                let Some((area, toggle)) = self.organism_status_geometry(row_index, bounds) else {
                    continue;
                };
                renderer.with_layer(clip, |renderer| {
                    let color = organism_tone_color(presentation.tone, self.theme);
                    let (border_opacity, fill_opacity) = organism_card_opacity(presentation.tone);
                    renderer.fill_quad(
                        Quad {
                            bounds: area,
                            border: Border {
                                color: alpha(color, border_opacity),
                                width: 1.0,
                                radius: 6.0.into(),
                            },
                            shadow: Shadow::default(),
                            snap: true,
                        },
                        Background::Color(alpha(color, fill_opacity)),
                    );
                    chrome_text(
                        renderer,
                        if rows == 1 { "▸" } else { "▾" },
                        toggle,
                        self.mono,
                        self.metrics.font_size * 0.82,
                        alpha(default_fg, 0.6),
                        clip,
                    );
                    if rows == 1 {
                        chrome_text(
                            renderer,
                            &presentation.glyph,
                            Rectangle {
                                x: area.x + 12.0,
                                width: 6.0 * cw,
                                ..area
                            },
                            self.mono,
                            self.metrics.font_size * 0.82,
                            color,
                            clip,
                        );
                        chrome_text(
                            renderer,
                            &format!("ASCII organism · {}", presentation.status),
                            Rectangle {
                                x: area.x + 12.0 + 6.0 * cw,
                                width: (area.width - 24.0 - 9.0 * cw).max(0.0),
                                ..area
                            },
                            self.mono,
                            self.metrics.font_size,
                            alpha(default_fg, 0.7),
                            clip,
                        );
                        return;
                    }
                    let status_ch = ch * 0.82;
                    let sprite_w = organism_block::BODY_COLS as f32 * cw * 0.82;
                    let sprite_x = area.x + 12.0;
                    let sprite_y = area.y + (area.height - 3.0 * status_ch) * 0.5;
                    let bold = iced::Font {
                        weight: iced::font::Weight::Bold,
                        ..self.mono
                    };
                    for (line, content) in presentation.sprite.lines().enumerate() {
                        chrome_text(
                            renderer,
                            content,
                            Rectangle {
                                x: sprite_x,
                                y: sprite_y + line as f32 * status_ch,
                                width: sprite_w,
                                height: status_ch,
                            },
                            bold,
                            self.metrics.font_size * 0.82,
                            color,
                            clip,
                        );
                    }
                    let detail_x = sprite_x + sprite_w + 12.0;
                    let detail_w = (area.x + area.width - 12.0 - 3.0 * cw - detail_x).max(0.0);
                    if detail_w > 100.0 {
                        let text_h = ((area.height - 16.0 - 6.0) / 3.0).min(ch);
                        let top = area.y + 8.0;
                        chrome_text(
                            renderer,
                            "ASCII organism",
                            Rectangle {
                                x: detail_x,
                                y: top,
                                width: detail_w,
                                height: text_h,
                            },
                            bold,
                            self.metrics.font_size,
                            default_fg,
                            clip,
                        );
                        chrome_text(
                            renderer,
                            &presentation.status,
                            Rectangle {
                                x: detail_x,
                                y: top + text_h + 3.0,
                                width: detail_w,
                                height: text_h,
                            },
                            self.mono,
                            self.metrics.font_size,
                            if matches!(
                                presentation.tone,
                                Some(
                                    jterm_core::organism::Tone::Success
                                        | jterm_core::organism::Tone::Error
                                )
                            ) {
                                color
                            } else {
                                alpha(default_fg, 0.85)
                            },
                            clip,
                        );
                        chrome_text(
                            renderer,
                            &presentation.explanation,
                            Rectangle {
                                x: detail_x,
                                y: top + 2.0 * (text_h + 3.0),
                                width: detail_w,
                                height: text_h,
                            },
                            self.mono,
                            self.metrics.font_size,
                            alpha(default_fg, 0.5),
                            clip,
                        );
                        let badge_w = presentation.life.chars().count() as f32 * cw;
                        if detail_w > 14.0 * cw + 12.0 + badge_w {
                            chrome_text(
                                renderer,
                                presentation.life,
                                Rectangle {
                                    x: area.x + area.width - 12.0 - 3.0 * cw - badge_w,
                                    y: top,
                                    width: badge_w,
                                    height: text_h,
                                },
                                self.mono,
                                self.metrics.font_size,
                                alpha(default_fg, 0.5),
                                clip,
                            );
                        }
                    }
                });
            }
        }

        // One padded/bordered native body, no overlay label. The entire old and
        // new primitive lists are redrawn on movement, avoiding stale pixels.
        if let Some(geometry) = self.painted_organism_geometry(
            bounds,
            viewport,
            _tree.state.downcast_ref::<State>().body_geometry.as_ref(),
            _tree.state.downcast_ref::<State>().body_frame,
            cursor.position().map(|p| (p.x, p.y)),
        ) {
            if let Some(body) = self.organism_body.as_ref() {
                let rect = Rectangle {
                    x: geometry.rect.x,
                    y: geometry.rect.y,
                    width: geometry.rect.width,
                    height: geometry.rect.height,
                };
                let size = jterm_core::reference_organism::SIZE
                    .min(rect.width)
                    .min(rect.height);
                renderer.draw_image(
                    iced::advanced::image::Image::new(crate::reference_organism::handle()),
                    Rectangle {
                        x: rect.x + (rect.width - size) * 0.5,
                        y: rect.y + (rect.height - size) * 0.5,
                        width: size,
                        height: size,
                    },
                    clip,
                );
                let speech = self.organism_speech_geometry(&geometry);
                log::debug!(target: "frost::reference_organism", "body={:?} speech={:?} owner_block={:?}", rect, speech, body.block);
                if let Some(speech) = speech {
                    let rgba =
                        |c: [u8; 4]| Color::from_rgba8(c[0], c[1], c[2], c[3] as f32 / 255.0);
                    let mut speech_border = rgba(jterm_core::reference_organism::SPEECH_BORDER);
                    // Preserve the existing quiet/error state hierarchy while
                    // the default reference contour remains unchanged.
                    speech_border.a *= organism_body_border_opacity(body.tone) / 0.5;
                    renderer.fill_quad(
                        Quad {
                            bounds: speech,
                            border: Border {
                                color: speech_border,
                                width: 1.0,
                                radius: jterm_core::reference_organism::SPEECH_RADIUS.into(),
                            },
                            shadow: Shadow::default(),
                            snap: true,
                        },
                        Background::Color(rgba(jterm_core::reference_organism::SPEECH_SURFACE)),
                    );
                    let sans = iced::Font::with_name(jterm_core::reference_shell::FONT_SANS);
                    let text_rect = |y, height| Rectangle {
                        x: speech.x + 10.0,
                        y: speech.y + y,
                        width: speech.width - 30.0,
                        height,
                    };
                    chrome_text(
                        renderer,
                        body.life,
                        text_rect(6.0, 14.0),
                        sans,
                        9.0,
                        rgba(jterm_core::reference_organism::AWAKE_COLOR),
                        clip,
                    );
                    chrome_text(
                        renderer,
                        &body.status,
                        text_rect(22.0, 15.0),
                        sans,
                        10.0,
                        Color::from_rgb8(225, 233, 246),
                        clip,
                    );
                    chrome_text(
                        renderer,
                        &body.explanation,
                        text_rect(39.0, 16.0),
                        sans,
                        8.0,
                        Color::from_rgb8(145, 162, 187),
                        clip,
                    );
                    chrome_text(
                        renderer,
                        "×",
                        Rectangle {
                            x: speech.x + speech.width - 20.0,
                            y: speech.y + 4.0,
                            width: 16.0,
                            height: 16.0,
                        },
                        sans,
                        12.0,
                        Color::from_rgb8(145, 162, 187),
                        clip,
                    );
                }
            }
        }

        // Cursor.
        if self.cursor_visible && belongs(self.cursor.0) {
            let (cr, cc) = self.cursor;
            let x = ox + cc as f32 * cw;
            let y = self.row_y(bounds, cr);
            let cur = self
                .dynamic_cursor
                .map(|(r, g, b)| Color::from_rgb8(r, g, b))
                .unwrap_or_else(|| self.theme.cursor_color());
            let cursor_cell = grid.get(cr).and_then(|r| r.get(cc));
            // A wide (CJK) glyph occupies two cells; the cursor must cover both.
            let cursor_w = if cursor_cell.is_some_and(|c| c.flags.wide()) {
                cw * 2.0
            } else {
                cw
            };
            let shape_bounds = match self.cursor_shape {
                CursorShape::Block => Rectangle {
                    x,
                    y,
                    width: cursor_w,
                    height: ch,
                },
                CursorShape::Underline => {
                    let h = (ch * 0.12).clamp(1.0, 3.0);
                    Rectangle {
                        x,
                        y: y + ch - h,
                        width: cursor_w,
                        height: h,
                    }
                }
                CursorShape::Beam => {
                    let w = (cw * 0.12).clamp(1.0, 3.0);
                    Rectangle {
                        x,
                        y,
                        width: w,
                        height: ch,
                    }
                }
            };
            if self.focused {
                renderer.fill_quad(solid_quad(shape_bounds), Background::Color(cur));
                if self.cursor_shape == CursorShape::Block {
                    if let Some(cell) = cursor_cell.filter(|cell| !cell.flags.concealed()) {
                        let glyph = cell.character;
                        if glyph != ' ' && glyph != '\0' {
                            let content = glyph.to_string();
                            let shaping = glyph_shaping(&content);
                            renderer.fill_text(
                                Text {
                                    content,
                                    bounds: Size::new(cursor_w, ch),
                                    size: Pixels(self.metrics.font_size),
                                    line_height: text::LineHeight::Absolute(Pixels(ch)),
                                    font: terminal_glyph_font(
                                        glyph,
                                        self.mono,
                                        self.cjk_mono,
                                        self.symbol_mono,
                                        self.math_symbol,
                                        self.nerd_symbol,
                                        cell.flags.italic(),
                                    ),
                                    align_x: text::Alignment::Center,
                                    align_y: iced::alignment::Vertical::Center,
                                    shaping,
                                    wrapping: text::Wrapping::None,
                                },
                                Point::new(x + cursor_w / 2.0, y + ch / 2.0),
                                default_bg,
                                clip,
                            );
                        }
                    }
                }
            } else if self.cursor_shape == CursorShape::Block {
                let cursor_border = Quad {
                    bounds: shape_bounds,
                    border: Border {
                        color: cur,
                        width: 1.0,
                        radius: 0.0.into(),
                    },
                    shadow: Shadow::default(),
                    snap: true,
                };
                renderer.fill_quad(cursor_border, Background::Color(Color::TRANSPARENT));
            } else {
                renderer.fill_quad(solid_quad(shape_bounds), Background::Color(cur));
            }
        }
    }

    fn paint_scrollbar<Renderer: iced::advanced::Renderer>(
        &self,
        renderer: &mut Renderer,
        bounds: Rectangle,
    ) {
        // Scrollbar (only when scrollback exists).
        if let Some((track_top, track_h, sb_x, thumb_y, thumb_h)) = self.scrollbar_geometry(bounds)
        {
            let fg = self.theme.terminal_foreground();
            let track = Color { a: 0.10, ..fg };
            let thumb = Color { a: 0.45, ..fg };
            renderer.fill_quad(
                solid_quad(Rectangle {
                    x: sb_x,
                    y: track_top,
                    width: SCROLLBAR_WIDTH,
                    height: track_h,
                }),
                Background::Color(track),
            );
            renderer.fill_quad(
                Quad {
                    bounds: Rectangle {
                        x: sb_x + 1.0,
                        y: thumb_y,
                        width: SCROLLBAR_WIDTH - 2.0,
                        height: thumb_h,
                    },
                    border: Border {
                        color: Color::TRANSPARENT,
                        width: 0.0,
                        radius: ((SCROLLBAR_WIDTH - 2.0) / 2.0).into(),
                    },
                    shadow: Shadow::default(),
                    snap: true,
                },
                Background::Color(thumb),
            );
            // Failed-block (red) and bookmarked-block (amber) markers along the
            // scrollbar track (Block & Unified modes). Painted after the thumb
            // so markers under the thumb remain scannable, with contrast-safe
            // dark/light ink and a side-by-side split when both coincide.
            let default_bg = self
                .dynamic_bg
                .map(|(r, g, b)| Color::from_rgb8(r, g, b))
                .unwrap_or_else(|| self.theme.terminal_background());
            let near_fraction =
                |a: f32, b: f32| ((a.clamp(0.0, 1.0) - b.clamp(0.0, 1.0)).abs() * track_h) < 3.5;
            if !self.block_markers.is_empty() {
                let red = crate::theme::legible_accent(self.theme.ansi_color(1), default_bg, fg);
                for &fraction in &self.block_markers {
                    let coincident = self
                        .block_bookmark_markers
                        .iter()
                        .any(|&other| near_fraction(fraction, other));
                    let tick = scrollbar_marker_rect(
                        sb_x, track_top, track_h, fraction, false, coincident,
                    );
                    renderer.fill_quad(
                        Quad {
                            bounds: tick.bounds,
                            border: Border {
                                color: Color::TRANSPARENT,
                                width: 0.0,
                                radius: tick.radius.into(),
                            },
                            shadow: Shadow::default(),
                            snap: true,
                        },
                        Background::Color(Color { a: 0.92, ..red }),
                    );
                }
            }
            if !self.block_bookmark_markers.is_empty() {
                let amber = crate::theme::legible_accent(self.theme.ansi_color(3), default_bg, fg);
                for &fraction in &self.block_bookmark_markers {
                    let coincident = self
                        .block_markers
                        .iter()
                        .any(|&other| near_fraction(fraction, other));
                    let tick =
                        scrollbar_marker_rect(sb_x, track_top, track_h, fraction, true, coincident);
                    renderer.fill_quad(
                        Quad {
                            bounds: tick.bounds,
                            border: Border {
                                color: Color::TRANSPARENT,
                                width: 0.0,
                                radius: tick.radius.into(),
                            },
                            shadow: Shadow::default(),
                            snap: true,
                        },
                        Background::Color(Color { a: 0.96, ..amber }),
                    );
                }
            }
        }
    }
}

impl<Message, Renderer> Widget<Message, iced::Theme, Renderer> for TermWidget<'_, Message>
where
    Renderer: text::Renderer<Font = iced::Font>
        + crate::media_texture::VideoRenderer
        + iced::advanced::image::Renderer<Handle = iced::advanced::image::Handle>,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            terminal_mode: Some(self.terminal_mode),
            mode_epoch: self.mode_epoch,
            ..State::default()
        })
    }

    fn diff(&self, tree: &mut Tree) {
        let state = tree.state.downcast_mut::<State>();
        if state.terminal_mode != Some(self.terminal_mode) || state.mode_epoch != self.mode_epoch {
            // App ownership has already retired synchronously at its mode or
            // visible-pane ownership boundary.
            // This covers retained local controls, including a same-batch mode
            // round trip that never rendered the intermediate presentation.
            *state = State {
                terminal_mode: Some(self.terminal_mode),
                mode_epoch: self.mode_epoch,
                ..State::default()
            };
        }
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.max())
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        // Do not capture focus changes: sibling widgets also need to retire
        // their gestures. This precedes IME and absent-callback early exits.
        if tree.state.downcast_mut::<State>().reset_on_unfocused(event) {
            return;
        }
        if let Event::Keyboard(iced::keyboard::Event::ModifiersChanged(modifiers)) = event {
            let state = tree.state.downcast_mut::<State>();
            state.pointer_modifiers = Some(*modifiers);
            state.sync_app_wheel_alt(
                (self.app_wheel_reporting && !modifiers.shift() && !modifiers.control())
                    .then_some(modifiers.alt()),
            );
        }
        if !self.projection_available {
            // Keep IME input usable without positioning it at a guessed terminal
            // cell. This is a fixed host surface, not content-derived geometry.
            if self.focused
                && matches!(
                    event,
                    Event::Window(iced::window::Event::RedrawRequested(_))
                )
            {
                let bounds = layout.bounds();
                let preedit =
                    self.preedit
                        .as_ref()
                        .map(|(content, selection)| input_method::Preedit {
                            content: content.as_str(),
                            selection: selection.clone(),
                            text_size: Some(Pixels(self.metrics.font_size)),
                        });
                shell.request_input_method(&InputMethod::Enabled {
                    cursor: Rectangle::new(bounds.position(), Size::new(1.0, self.metrics.cell_h)),
                    purpose: input_method::Purpose::Terminal,
                    preedit,
                });
            }
            let state = tree.state.downcast_mut::<State>();
            let left = MouseButton::Left.slot();
            let dragging =
                self.retained_inline_text && state.dragging && state.published_presses[left];
            *state = State {
                terminal_mode: state.terminal_mode,
                mode_epoch: state.mode_epoch,
                pointer_modifiers: state.pointer_modifiers,
                dragging,
                ..State::default()
            };
            state.published_presses[left] = dragging;
            if let Some(on_mouse) = self.on_mouse.as_ref().filter(|_| self.retained_inline_text) {
                let bounds = self.prompt_presentation_bounds(layout.bounds(), viewport);
                if let Some(input) =
                    self.retained_text_input(state, event, cursor, bounds, viewport)
                {
                    shell.publish(on_mouse(input, None));
                }
            }
            if matches!(event, Event::Mouse(_) | Event::Touch(_)) {
                shell.capture_event();
            }
            return;
        }
        let bounds = self.prompt_presentation_bounds(layout.bounds(), viewport);
        // A native speech close is chrome, not a terminal reading gesture.
        // Consume it before canvas pause and before any PTY mouse bookkeeping.
        if self.organism_expanded
            && matches!(
                event,
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            )
        {
            if let (Some(pos), Some(toggle)) = (
                cursor.position_over(bounds),
                self.on_organism_toggle.as_ref(),
            ) {
                let previous = tree.state.downcast_ref::<State>();
                if let Some(speech) = self
                    .painted_organism_geometry(
                        bounds,
                        viewport,
                        previous.body_geometry.as_ref(),
                        previous.body_frame,
                        Some((pos.x, pos.y)),
                    )
                    .and_then(|body| self.organism_speech_geometry(&body))
                {
                    let close = Rectangle {
                        x: speech.x + speech.width - 24.0,
                        y: speech.y,
                        width: 24.0,
                        height: 24.0,
                    };
                    if close.contains(pos) {
                        let state = tree.state.downcast_mut::<State>();
                        state.consumed_presses[MouseButton::Left.slot()] = true;
                        state.published_presses[MouseButton::Left.slot()] = false;
                        state.dragging = false;
                        shell.publish(toggle(false));
                        shell.capture_event();
                        return;
                    }
                }
            }
        }
        if matches!(event, Event::Mouse(mouse::Event::ButtonPressed(_)))
            && cursor.position_over(bounds).is_some()
        {
            if let Some(pause) = &self.on_canvas_pause {
                shell.publish(pause());
            }
        }
        if self
            .codex_wheel
            .and_then(|m| m.transition.as_ref())
            .is_some_and(|t| t.remaining() > 0.)
        {
            shell.request_redraw();
        }
        if self.canvas_animating
            && matches!(
                event,
                Event::Window(iced::window::Event::RedrawRequested(_))
            )
        {
            // Publish animation updates through window::frames after presentation.
            // A message here re-enters Iced's layout pass with the same timestamp.
            shell.request_redraw();
        }
        // Observe the exact geometry used by draw, without capturing the event.
        // A redraw/layout/projection change revokes a visit, never creates one.
        if let Some(callback) = self.on_organism.as_ref() {
            let point = cursor.position().map(|p| (p.x, p.y));
            let geometry = self.painted_organism_geometry(
                bounds,
                viewport,
                tree.state.downcast_ref::<State>().body_geometry.as_ref(),
                tree.state.downcast_ref::<State>().body_frame,
                point,
            );
            let walking =
                self.organism_walking(geometry.as_ref(), tree.state.downcast_ref::<State>(), point);
            let state = tree.state.downcast_mut::<State>();
            state.body_frame = self.organism_body.as_ref().map_or(0, |body| body.frame);
            if state.body_walking != walking {
                state.body_walking = walking;
                shell.request_redraw();
            }
            if state.body_geometry != geometry {
                // Iced redraws the complete primitive list, removing the old quad.
                shell.request_redraw();
                state.body_geometry = geometry.clone();
            }
            let inside = geometry
                .as_ref()
                .zip(point)
                .is_some_and(|(g, p)| g.rect.contains(p));
            let moved = matches!(event, Event::Mouse(mouse::Event::CursorMoved { .. }));
            if let Some(edge) =
                state
                    .organism_pointer
                    .observe(geometry.clone(), point, inside, moved)
            {
                shell.request_redraw();
                let ticket = match edge {
                    BodyEdge::Enter => self.organism_offer,
                    BodyEdge::Exit => self.organism_exit,
                    BodyEdge::Geometry => None,
                };
                shell.publish(callback(OrganismBodyObservation {
                    geometry,
                    edge,
                    ticket,
                }));
            }
        }

        // Keep the input method enabled and positioned at the text cursor while
        // this pane is focused. The runtime only honors the request during a
        // RedrawRequested, and renders any supplied pre-edit as an over-the-spot
        // overlay anchored to `cursor`.
        if self.focused {
            if let Event::Window(iced::window::Event::RedrawRequested(_)) = event {
                let pad = self.metrics.padding;
                let (row, col) = self.cursor;
                let cursor_rect = Rectangle::new(
                    Point::new(
                        bounds.x
                            + pad
                            + self.metrics.block_gutter_width()
                            + col as f32 * self.metrics.cell_w,
                        self.row_y(bounds, row),
                    ),
                    Size::new(self.metrics.cell_w, self.metrics.cell_h),
                );
                if let Some(cursor_rect) = self.native_ime_cursor.unwrap_or(Some(cursor_rect)) {
                    let preedit =
                        self.preedit
                            .as_ref()
                            .map(|(content, selection)| input_method::Preedit {
                                content: content.as_str(),
                                selection: selection.clone(),
                                text_size: Some(Pixels(self.metrics.font_size)),
                            });
                    shell.request_input_method(&InputMethod::Enabled {
                        cursor: cursor_rect,
                        purpose: input_method::Purpose::Terminal,
                        preedit,
                    });
                }
            }
        }

        let Some(publish_mouse) = self.on_mouse.as_ref() else {
            return;
        };
        let on_mouse = |input| publish_mouse(input, None);
        let on_pointer =
            |input, col, row, pos| publish_mouse(input, self.cell_offset(pos, bounds, col, row));
        let state = tree.state.downcast_mut::<State>();

        if let Event::Window(iced::window::Event::RedrawRequested(now)) = event {
            let previous = state.selection_scroll_frame.replace(*now);
            if state.dragging && !state.scrollbar_dragging && (!self.canvas_app_mouse || self.shift)
            {
                if let (Some(pos), Some(scroll)) = (cursor.position(), &self.on_canvas_scroll) {
                    let content = self.canvas_content_bounds(bounds);
                    let top = content.y;
                    let bottom = content.y + content.height;
                    let distance = if pos.y < top {
                        top - pos.y
                    } else if pos.y > bottom {
                        bottom - pos.y
                    } else {
                        0.0
                    };
                    let position = self.canvas_position.unwrap_or(self.scroll_offset as f64);
                    let can_scroll = (distance > 0.0 && position < self.scrollback_len as f64)
                        || (distance < 0.0 && position > 0.0);
                    if distance != 0.0 && can_scroll {
                        let dt = previous
                            .map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f64())
                            .min(0.05);
                        let speed = (f64::from(distance.abs() / self.metrics.cell_h.max(1.0)))
                            .clamp(1.0, 12.0)
                            * 12.0;
                        shell.publish(scroll(speed * dt * f64::from(distance.signum()), true));
                        let (col, row) = self.cell_at(pos, bounds);
                        shell.publish(on_pointer(
                            MouseInput::Drag {
                                col,
                                row,
                                count: state.click_count,
                            },
                            col,
                            row,
                            pos,
                        ));
                        shell.request_redraw();
                    }
                }
            }
        }
        if state.dragging && matches!(event, Event::Mouse(mouse::Event::CursorMoved { .. })) {
            shell.request_redraw();
        }

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(btn)) => {
                let Some(pos) = cursor.position_over(bounds) else {
                    return;
                };
                let (col, row) = self.cell_at(pos, bounds);
                let button = match btn {
                    mouse::Button::Left => MouseButton::Left,
                    mouse::Button::Middle => MouseButton::Middle,
                    mouse::Button::Right => MouseButton::Right,
                    _ => return,
                };
                if button == MouseButton::Left {
                    state.header_drag_press = None;
                    state.link_press = None;
                    state.image_press = None;
                }
                if button == MouseButton::Left {
                    // A second press always supersedes an unfinished summary
                    // gesture, even if the release was lost outside the pane.
                    state.summary_press = None;
                }
                let (shift, ctrl, alt) = self.mouse_modifiers(state);
                // Grabbing the scrollbar gutter starts a scroll drag, not a
                // text selection.
                if button == MouseButton::Left {
                    if let Some((_, _, sb_x, thumb_y, thumb_h)) = self.scrollbar_geometry(bounds) {
                        if pos.x >= sb_x {
                            state.scrollbar_grab_offset =
                                if (thumb_y..=thumb_y + thumb_h).contains(&pos.y) {
                                    pos.y - thumb_y
                                } else {
                                    thumb_h / 2.0
                                };
                            state.scrollbar_dragging = true;
                            state.published_presses[MouseButton::Left.slot()] = false;
                            shell.publish(on_mouse(self.scrollbar_input(
                                pos.y,
                                bounds,
                                state.scrollbar_grab_offset,
                            )));
                            shell.capture_event();
                            return;
                        }
                    }
                }
                if button == MouseButton::Left && self.organism_toggle_at(pos, bounds, viewport) {
                    if let Some(toggle) = self.on_organism_toggle.as_ref() {
                        state.consumed_presses[button.slot()] = true;
                        state.published_presses[button.slot()] = false;
                        state.dragging = false;
                        shell.publish(toggle(!self.organism_expanded));
                        shell.capture_event();
                        return;
                    }
                }
                if button == MouseButton::Left
                    && self
                        .chat_submit_geometry(bounds, viewport)
                        .is_some_and(|rect| rect.contains(pos))
                {
                    if let Some(submit) = &self.on_chat_submit {
                        state.consume_spacer_press(button, true);
                        shell.publish(submit());
                        shell.capture_event();
                        return;
                    }
                }
                if state.consume_spacer_press(
                    button,
                    self.blocks.get(row).is_some_and(|block| {
                        block.host_spacer
                            || (block.native_header.is_some() && button == MouseButton::Middle)
                    }),
                ) {
                    shell.capture_event();
                    return;
                }
                // Count every left press before deciding ownership. A first
                // header click belongs to Block Mode, but a rapid second/third
                // click on the same cell must fall through to native word/line
                // selection instead of being trapped as repeated block clicks.
                let count = if button == MouseButton::Left {
                    let now = Instant::now();
                    let same_cell = state
                        .last_click
                        .map(|(t, c, r)| {
                            c == col
                                && r == row
                                && now.duration_since(t).as_millis() <= MULTI_CLICK_MS
                        })
                        .unwrap_or(false);
                    state.click_count = if same_cell { state.click_count + 1 } else { 1 };
                    state.last_click = Some((now, col, row));
                    state.click_count
                } else {
                    1
                };

                // Finished rows are a static card surface even if a live app
                // currently has primary-buffer mouse reporting enabled. Only
                // the active/live rows belong to that app. Exclude the
                // scrollbar track and vertical padding from card hit testing.
                let grid_top = bounds.y + self.metrics.padding;
                let grid_bottom = grid_top
                    + self
                        .grid
                        .len()
                        .saturating_sub(usize::from(self.canvas.head)) as f32
                        * self.metrics.cell_h;
                let before_scrollbar = self
                    .scrollbar_geometry(bounds)
                    .is_none_or(|(_, _, sb_x, _, _)| pos.x < sb_x);
                let over_grid = pos.y >= grid_top && pos.y < grid_bottom;
                let grid_left = bounds.x + self.metrics.padding + self.metrics.block_gutter_width();
                let grid_width = self
                    .grid
                    .first()
                    .map_or(0.0, |cells| cells.len() as f32 * self.metrics.cell_w);
                let scrollbar_left = self
                    .scrollbar_geometry(bounds)
                    .map_or(bounds.x + bounds.width, |(_, _, x, _, _)| x);
                let grid_right = (grid_left + grid_width).min(scrollbar_left);
                let over_grid_columns = pos.x >= grid_left && pos.x < grid_right;
                if !self.chat_terminal_point_allowed(pos, bounds, viewport) {
                    state.consume_spacer_press(button, true);
                    shell.capture_event();
                    return;
                }
                let block_row = self.blocks.get(row);
                let collapsed_summary = (over_grid && before_scrollbar && over_grid_columns)
                    .then(|| block_row.and_then(|block| block.collapsed_summary))
                    .flatten();
                let finalized = over_grid
                    && before_scrollbar
                    && block_row.is_some_and(|block| block.selectable);
                let row_is_header = collapsed_summary.is_none()
                    && block_row.is_some_and(|block| col < block.header_end_col);
                let app_eligible = app_mouse_surface_eligible(
                    over_grid,
                    over_grid_columns,
                    self.app_mouse_full_grid,
                    collapsed_summary.is_none()
                        && block_row.is_some_and(|block| block.app_eligible),
                );
                let link_eligible = collapsed_summary.is_none()
                    && link_surface_eligible(
                        over_grid && over_grid_columns,
                        finalized,
                        row_is_header,
                    );
                // A synthetic summary is a host control, not terminal text.
                // Left activation completes only after stable release; middle
                // is deliberately swallowed; right continues into the stable
                // finalized-card menu path below.
                if let Some(summary) = collapsed_summary {
                    if button != MouseButton::Right {
                        state.consumed_presses[button.slot()] = true;
                        state.published_presses[button.slot()] = false;
                        state.dragging = false;
                        if button == MouseButton::Left && count == 1 {
                            if let Some(projection_key) = self.projection_key.clone() {
                                state.summary_press = Some(SummaryPress {
                                    key: summary.key,
                                    projection_key,
                                    point: pos,
                                    dragged: false,
                                });
                            }
                        }
                        shell.capture_event();
                        return;
                    }
                }
                let action_hit = (button == MouseButton::Left && count == 1 && finalized)
                    .then(|| block_row.filter(|row| row.actions && row.badge.is_some()))
                    .flatten()
                    .and_then(|_| {
                        let card_inset = if self.block_compact {
                            BLOCK_CARD_COMPACT_INSET
                        } else {
                            BLOCK_CARD_INSET
                        };
                        let text_right =
                            bounds.x + bounds.width - self.metrics.padding - SCROLLBAR_WIDTH;
                        let (copy, more, _) = block_action_geometry(
                            text_right,
                            card_inset,
                            self.row_y(bounds, row),
                            self.metrics.cell_w,
                            self.metrics.cell_h,
                        );
                        if copy.contains(pos) {
                            Some(BlockMouseAction::Copy)
                        } else if more.contains(pos) {
                            Some(BlockMouseAction::Menu)
                        } else {
                            None
                        }
                    });
                let over_unified_rail = unified_left_rail_hit(
                    self.terminal_mode,
                    pos,
                    bounds,
                    grid_left,
                    over_grid,
                    finalized,
                    collapsed_summary.is_some(),
                    self.app_wheel_reporting || app_eligible,
                );
                // Chat bubbles keep their menu-only cards. Block cards select
                // from their header row like the non-projected Block surface;
                // Unified zones also allow selecting from their left semantic
                // rail strip strictly left of column 0.
                let block = if action_hit.is_some() {
                    action_hit
                } else if !self.chat_rows.is_empty()
                    && self.terminal_mode != crate::config::TerminalMode::Block
                {
                    chat_card_mouse_action(button, finalized)
                } else if finalized && block_row.is_some_and(|row| row.native_header.is_some()) {
                    native_header_action(button, pos.x, bounds, self.metrics, shift, ctrl)
                } else {
                    block_mouse_action(
                        button,
                        finalized,
                        row_is_header || over_unified_rail,
                        shift,
                        ctrl,
                        count,
                    )
                };
                let block_zone_id = block.and_then(|_| block_row.and_then(|row| row.zone_id));
                let link_candidate = block.is_none()
                    && !alt
                    && ctrl_link_eligible(button, count, ctrl, shift, link_eligible);
                let target = link_candidate.then(|| self.link_at(col, row)).flatten();
                let link = link_candidate && target.is_some();
                let consumed = block.is_some() || link;
                if consumed {
                    state.consumed_presses[button.slot()] = true;
                    state.published_presses[button.slot()] = false;
                } else {
                    state.consumed_presses[button.slot()] = false;
                    state.published_presses[button.slot()] = true;
                }
                if button == MouseButton::Left {
                    state.dragging = !consumed;
                }
                let press = MouseInput::Press {
                    col,
                    row,
                    button,
                    shift,
                    alt,
                    ctrl,
                    count,
                    finalized,
                    link_eligible,
                    app_eligible,
                    block,
                    block_zone_id,
                    link,
                    link_revision: self.link_revision,
                    x: pos.x,
                    y: pos.y,
                };
                // Clicking a completed command still selects its card. A drag
                // from its real prompt text switches to native text selection;
                // synthetic headers, left-rail clicks, buttons and modified
                // card actions keep their exclusive control ownership.
                if block == Some(BlockMouseAction::Replace)
                    && block_row.is_some_and(|row| row.native_header.is_none())
                    && !over_unified_rail
                    && !shift
                    && !ctrl
                    && !alt
                {
                    if let Some(key) = self.projection_key.clone() {
                        let mut text_press = press;
                        if let MouseInput::Press {
                            block,
                            block_zone_id,
                            ..
                        } = &mut text_press
                        {
                            *block = None;
                            *block_zone_id = None;
                        }
                        state.header_drag_press = Some((text_press, key));
                    }
                }
                if link || (link_candidate && !app_eligible) {
                    state.link_press = Some((press, target.cloned()));
                }
                // Observe a normal click without splitting an application's
                // press/release pair or taking ownership of a text drag.
                if button == MouseButton::Left && count == 1 && !consumed {
                    state.image_press = self
                        .image_at(pos, bounds, viewport)
                        .map(|image| (pos, image.handle.id(), ctrl));
                }
                if !link {
                    shell.publish(on_pointer(press, col, row, pos));
                }
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                let pos = cursor.position().unwrap_or(Point::new(bounds.x, bounds.y));
                if state
                    .image_press
                    .is_some_and(|(start, _, _)| start.distance(pos) > 4.0)
                {
                    state.image_press = None;
                }
                if state
                    .link_press
                    .as_ref()
                    .is_some_and(|(press, _)| link_dragged(*press, pos))
                {
                    state.link_press = None;
                }
                if let Some((press, key)) = state.header_drag_press.as_ref() {
                    if self.projection_key.as_ref() != Some(key) {
                        state.header_drag_press = None;
                    } else if let MouseInput::Press { col, row, .. } = *press {
                        if self.cell_at(pos, bounds) != (col, row) {
                            let press = *press;
                            state.header_drag_press = None;
                            state.consumed_presses[MouseButton::Left.slot()] = false;
                            state.published_presses[MouseButton::Left.slot()] = true;
                            state.dragging = true;
                            shell.publish(on_mouse(press));
                        }
                    }
                }
                if let Some(press) = state.summary_press.as_mut() {
                    let dx = pos.x - press.point.x;
                    let dy = pos.y - press.point.y;
                    if dx * dx + dy * dy > 9.0 {
                        press.dragged = true;
                    }
                    shell.capture_event();
                    return;
                }
                if state.scrollbar_dragging {
                    // The dock can mask the cursor as the thumb crosses it.
                    // Keep the captured drag in pane coordinates, falling back
                    // to the motion event instead of the top of the terminal.
                    let drag = cursor.land().position().unwrap_or(*position);
                    shell.publish(on_mouse(self.scrollbar_input(
                        drag.y,
                        bounds,
                        state.scrollbar_grab_offset,
                    )));
                    shell.capture_event();
                    return;
                }
                if !state.dragging {
                    use jterm_engine::mouse::MouseTracking::{Any, Drag};
                    if self.cell_hover
                        || self.pixel_tracking.is_some_and(|tracking| {
                            tracking == Any
                                || (tracking == Drag
                                    && state.published_presses.iter().any(|pressed| *pressed))
                        })
                    {
                        if let Some(at) = bounds
                            .intersection(viewport)
                            .and_then(|view| cursor.position_over(view))
                        {
                            let (col, row) = self.cell_at(at, bounds);
                            let app_eligible = self.app_mouse_full_grid
                                || self.blocks.get(row).is_some_and(|block| block.app_eligible);
                            if app_eligible
                                && self.over_real_grid(at, bounds)
                                && self.chat_terminal_point_allowed(at, bounds, viewport)
                            {
                                // Fractional cell widths may round differently in
                                // logical and physical space. Only 1016 needs an offset.
                                let offset = self.cell_offset(at, bounds, col, row);
                                if self.cell_hover || offset.is_some() {
                                    shell.publish(publish_mouse(
                                        MouseInput::AppMotion { col, row },
                                        offset,
                                    ));
                                }
                            }
                        }
                    }
                    return;
                }
                let (col, row) = self.cell_at(pos, bounds);
                shell.publish(on_pointer(
                    MouseInput::Drag {
                        col,
                        row,
                        count: state.click_count,
                    },
                    col,
                    row,
                    pos,
                ));
            }
            Event::Mouse(mouse::Event::ButtonReleased(btn)) => {
                let button = match btn {
                    mouse::Button::Left => MouseButton::Left,
                    mouse::Button::Middle => MouseButton::Middle,
                    mouse::Button::Right => MouseButton::Right,
                    _ => return,
                };
                if button == MouseButton::Left {
                    state.header_drag_press = None;
                    if let Some(press) = state.summary_press.take() {
                        state.consumed_presses[button.slot()] = false;
                        state.published_presses[button.slot()] = false;
                        state.dragging = false;
                        let current = cursor.position_over(bounds).and_then(|position| {
                            let (col, row) = self.cell_at(position, bounds);
                            let grid_left =
                                bounds.x + self.metrics.padding + self.metrics.block_gutter_width();
                            let grid_width = self
                                .grid
                                .first()
                                .map_or(0.0, |cells| cells.len() as f32 * self.metrics.cell_w);
                            let scrollbar_left = self
                                .scrollbar_geometry(bounds)
                                .map_or(bounds.x + bounds.width, |(_, _, x, _, _)| x);
                            (position.x >= grid_left
                                && position.x < (grid_left + grid_width).min(scrollbar_left))
                            .then(|| {
                                self.blocks
                                    .get(row)
                                    .and_then(|block| block.collapsed_summary)
                                    .map(|summary| (col, summary))
                            })
                            .flatten()
                        });
                        let activation = stable_summary_activation(
                            press,
                            current.map(|(_, summary)| summary),
                            self.projection_key.as_ref(),
                        );
                        if let Some(activation) = activation {
                            if let Some(on_summary) = self.on_summary.as_ref() {
                                shell.publish(on_summary(activation));
                            }
                        }
                        shell.capture_event();
                        return;
                    }
                }
                if button == MouseButton::Left {
                    if let Some((start, id, copy)) = state.image_press.take() {
                        if let Some(image) = cursor
                            .position_over(bounds)
                            .filter(|pos| copy == self.ctrl && start.distance(*pos) <= 4.0)
                            .and_then(|pos| self.image_at(pos, bounds, viewport))
                            .filter(|image| image.handle.id() == id)
                        {
                            image.activate(copy);
                        }
                    }
                    if let Some((mut press, target)) = state.link_press.take() {
                        let activated = cursor
                            .position_over(bounds)
                            .filter(|&pos| !link_dragged(press, pos))
                            .and_then(|pos| self.link_cell_at_position(pos, bounds))
                            .is_some_and(|(col, row)| {
                                let MouseInput::Press {
                                    col: pressed_col,
                                    row: pressed_row,
                                    link,
                                    link_revision,
                                    ctrl,
                                    ..
                                } = &mut press
                                else {
                                    return false;
                                };
                                if !*ctrl {
                                    return false;
                                }
                                let same_cell = *link_revision == self.link_revision
                                    && (*pressed_col, *pressed_row) == (col, row);
                                let valid = match (target.as_ref(), self.link_at(col, row)) {
                                    (Some(target), Some(current)) => current.same_reference(target),
                                    (None, Some(_)) => same_cell,
                                    (_, None) => false,
                                };
                                if valid {
                                    *pressed_col = col;
                                    *pressed_row = row;
                                    *link_revision = self.link_revision;
                                    *link = true;
                                    shell.publish(on_mouse(press));
                                    true
                                } else {
                                    false
                                }
                            });
                        if activated {
                            state.published_presses[button.slot()] = false;
                            state.consumed_presses[button.slot()] = true;
                            state.dragging = false;
                        }
                    }
                }
                if state.consumed_presses[button.slot()] {
                    state.consumed_presses[button.slot()] = false;
                    shell.capture_event();
                    return;
                }
                // Press ownership, not current hover, routes release. This is
                // essential for right/middle application-mouse gestures: they
                // never arm text dragging, but moving outside the pane before
                // release must still deliver the matching button-up.
                if !owns_mouse_release(
                    &state.published_presses,
                    state.dragging,
                    state.scrollbar_dragging,
                    button,
                ) {
                    return;
                }
                state.published_presses[button.slot()] = false;
                if button == MouseButton::Left {
                    if state.scrollbar_dragging {
                        state.scrollbar_dragging = false;
                        shell.capture_event();
                        return;
                    }
                    // Only a press that armed the drag pipeline emits a
                    // Release. A consumed block press never sets `dragging`,
                    // so no Release (and no selection copy) follows it.
                    if !state.dragging {
                        return;
                    }
                    state.dragging = false;
                }
                let pos = cursor.position().unwrap_or(Point::new(bounds.x, bounds.y));
                let (col, row) = self.cell_at(pos, bounds);
                let release = MouseInput::Release { col, row, button };
                let offset = cursor
                    .position_over(bounds)
                    .and_then(|at| self.cell_offset(at, bounds, col, row));
                shell.publish(publish_mouse(release, offset));
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                state.image_press = None;
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                state.image_press = None;
                let (shift, ctrl, alt) = self.mouse_modifiers(state);
                let Some(pos) = cursor.position_over(bounds) else {
                    return;
                };
                let (dy, precise) = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => (*y, false),
                    mouse::ScrollDelta::Pixels { y, .. } => {
                        (*y / self.metrics.cell_h.max(1.0), true)
                    }
                };
                if dy == 0.0 || !dy.is_finite() {
                    return;
                }
                let (col, row) = self.cell_at(pos, bounds);
                let block_row = self.blocks.get(row);
                let grid_top = bounds.y + self.metrics.padding;
                let grid_bottom = grid_top
                    + self
                        .grid
                        .len()
                        .saturating_sub(usize::from(self.canvas.head)) as f32
                        * self.metrics.cell_h;
                let grid_left = bounds.x + self.metrics.padding + self.metrics.block_gutter_width();
                let grid_width = self
                    .grid
                    .first()
                    .map_or(0.0, |cells| cells.len() as f32 * self.metrics.cell_w);
                let scrollbar_left = self
                    .scrollbar_geometry(bounds)
                    .map_or(bounds.x + bounds.width, |(_, _, x, _, _)| x);
                let app_eligible = app_mouse_surface_eligible(
                    pos.y >= grid_top && pos.y < grid_bottom,
                    pos.x >= grid_left && pos.x < (grid_left + grid_width).min(scrollbar_left),
                    self.app_mouse_full_grid,
                    block_row.is_some_and(|block| block.app_eligible),
                );
                tree.state.downcast_mut::<State>().sync_app_wheel_alt(
                    (self.app_wheel_reporting && app_eligible && !shift && !ctrl).then_some(alt),
                );
                let alternate_generation = alternate_wheel_generation(
                    self.alternate_generation,
                    shift,
                    ctrl,
                    app_eligible,
                );
                tree.state
                    .downcast_mut::<State>()
                    .sync_alternate_generation(alternate_generation);
                if !(ctrl || (self.canvas_app_mouse && app_eligible && !shift)) {
                    if let Some(scroll) = &self.on_canvas_scroll {
                        tree.state.downcast_mut::<State>().scroll_accum = 0.0;
                        shell.publish(scroll(f64::from(dy), precise));
                        shell.request_redraw();
                        shell.capture_event();
                        return;
                    }
                }
                // Alternate-screen/mouse-reporting applications keep their
                // terminal protocol's whole-line wheel reports.
                let state = tree.state.downcast_mut::<State>();
                let Some((up, lines)) = accumulated_app_wheel(&mut state.scroll_accum, dy) else {
                    shell.capture_event();
                    return;
                };
                shell.publish(on_pointer(
                    MouseInput::Wheel {
                        col,
                        row,
                        up,
                        alt,
                        ctrl,
                        shift,
                        lines,
                        app_eligible,
                        alternate_generation,
                    },
                    col,
                    row,
                    pos,
                ));
                shell.capture_event();
            }
            _ => {}
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        if !self.projection_available && !self.paint_retained_projection {
            return;
        }
        let bounds = self.prompt_presentation_bounds(layout.bounds(), viewport);
        let Some(surface_clip) = bounds.intersection(viewport) else {
            return;
        };
        renderer.with_layer(surface_clip, |renderer| {
            let default_bg = self
                .dynamic_bg
                .map(|(r, g, b)| Color::from_rgb8(r, g, b))
                .unwrap_or_else(|| self.theme.terminal_background());
            // Whole-widget background. At full opacity this is the classic opaque
            // fill. Below 1.0 the native pane already paints its translucent
            // background, so repainting it here would stack two alpha layers
            // and defeat transparency; only a per-pane OSC 11
            // override still needs its own (equally translucent) fill.
            if self.opacity >= 1.0 && !self.wallpaper {
                renderer.fill_quad(solid_quad(bounds), Background::Color(default_bg));
            } else if self.dynamic_bg.is_some() {
                renderer.fill_quad(
                    solid_quad(bounds),
                    Background::Color(Color {
                        a: self.opacity,
                        ..default_bg
                    }),
                );
            }
        });
        // The translated prompt may occupy the native widget's bottom
        // padding. The history's overscan clip must not cut off its last row.
        let prompt_clip = self.canvas.dock_start.is_some_and(|row| {
            let y = self.row_y(bounds, row);
            y >= viewport.y && y < viewport.y + viewport.height
        });
        let content_bounds = if self.shared_shell && prompt_clip {
            bounds
        } else {
            self.canvas_content_bounds(bounds)
        };
        let Some(clip) = content_bounds.intersection(viewport) else {
            return;
        };
        // Independent clips preserve the fixed Chat composer. History ink may
        // move beneath it but can never overpaint its text or submit target.
        let dock = self
            .canvas
            .dock_start
            .filter(|_| self.canvas.head)
            .map(|row| self.row_y(bounds, row))
            .filter(|y| *y > clip.y && *y < clip.y + clip.height);
        // The moving body is painted below. Only paint its complement here,
        // so each visible glyph is rasterized once during an animation.
        let travel = self
            .codex_wheel
            .and_then(|m| m.transition.as_ref())
            .map(|t| {
                t.begin_paint();
                (t, t.remaining())
            })
            .filter(|(t, remaining)| *remaining > 0. && t.old.row_view().len() == self.grid.len());
        let moving = travel.and_then(|(t, _)| {
            let x = bounds.x + self.metrics.padding + self.metrics.block_gutter_width();
            Rectangle {
                x: x + t.columns.start as f32 * self.metrics.cell_w,
                width: t.columns.len() as f32 * self.metrics.cell_w,
                y: self.row_y(bounds, t.band.start),
                height: t.band.len() as f32 * self.metrics.cell_h,
            }
            .intersection(&clip)
        });
        if let Some(y) = dock {
            for region in [
                Rectangle {
                    height: y - clip.y,
                    ..clip
                },
                Rectangle {
                    y,
                    height: clip.y + clip.height - y,
                    ..clip
                },
            ] {
                renderer.with_layer(region, |renderer| {
                    self.paint_canvas_surface(
                        tree,
                        renderer,
                        bounds,
                        cursor,
                        (viewport, region),
                        None,
                    );
                });
            }
        } else if let Some(band) = moving {
            for region in stationary_regions(clip, band) {
                if region.width > 0. && region.height > 0. {
                    renderer.with_layer(region, |renderer| {
                        self.paint_canvas_surface(
                            tree,
                            renderer,
                            bounds,
                            cursor,
                            (viewport, region),
                            None,
                        );
                    });
                }
            }
        } else {
            renderer.with_layer(clip, |renderer| {
                self.paint_canvas_surface(tree, renderer, bounds, cursor, (viewport, clip), None);
            });
        }
        if let Some((travel, remaining)) = travel {
            // Anchor the clip to the same physical grid as the text painter.
            // Its neighbor and the separator stay on the live surface.
            if let Some(band) = moving {
                let scale = self.pixel_scale.unwrap_or(1.) as f32;
                let scale = if scale.is_finite() && scale > 0. {
                    scale
                } else {
                    1.
                };
                let delta = (travel.rows as f32 * self.metrics.cell_h * scale).round() / scale;
                let tail = (delta * remaining * scale).round() / scale;
                renderer.with_layer(band, |renderer| {
                    // The pane already owns the background. Only move cell
                    // content and explicit colors so default cells continue
                    // to reveal the same wallpaper or translucent surface.
                    let exposed = if tail > 0. {
                        Rectangle {
                            y: band.y + band.height - tail,
                            height: tail,
                            ..band
                        }
                    } else {
                        Rectangle {
                            height: -tail,
                            ..band
                        }
                    };
                    let current = if tail > 0. {
                        Rectangle {
                            height: band.height - tail,
                            ..band
                        }
                    } else {
                        Rectangle {
                            y: band.y - tail,
                            height: band.height + tail,
                            ..band
                        }
                    };
                    for (view, dy, region) in [
                        (Some(travel.old.as_ref()), delta - tail, exposed),
                        (None, -tail, current),
                    ] {
                        renderer.with_layer(region, |renderer| {
                            renderer.with_translation(iced::Vector::new(0., dy), |renderer| {
                                self.paint_canvas_surface(
                                    tree,
                                    renderer,
                                    bounds,
                                    mouse::Cursor::Unavailable,
                                    (
                                        viewport,
                                        Rectangle {
                                            y: region.y - dy,
                                            ..region
                                        },
                                    ),
                                    view,
                                );
                            });
                        });
                    }
                });
            }
        }
        // Paint just once, outside scrolling snapshots. Position each glyph
        // by grid column even when the fallback font has a different advance.
        if !self.preview_hints.is_empty() {
            let ink = self
                .dynamic_fg
                .map(|(r, g, b)| Color::from_rgb8(r, g, b))
                .unwrap_or_else(|| self.theme.terminal_foreground());
            let origin = bounds.x + self.metrics.padding + self.metrics.block_gutter_width();
            for hint in &self.preview_hints {
                let y = self.row_y(bounds, hint.row);
                for (offset, ch) in hint.text.chars().enumerate() {
                    if ch == ' ' {
                        continue;
                    }
                    let area = Rectangle {
                        x: origin + (hint.col + offset) as f32 * self.metrics.cell_w,
                        y,
                        width: self.metrics.cell_w,
                        height: self.metrics.cell_h,
                    };
                    chrome_text(
                        renderer,
                        ch.encode_utf8(&mut [0; 4]),
                        area,
                        self.mono,
                        self.metrics.font_size,
                        ink,
                        clip,
                    );
                }
            }
        }
        renderer.with_layer(surface_clip, |renderer| {
            self.paint_scrollbar(renderer, bounds)
        });
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        if !self.projection_available {
            return mouse::Interaction::default();
        }
        if let Some(p) = cursor.position_over(self.canvas_content_bounds(layout.bounds())) {
            if self.on_chat_submit.is_some()
                && self
                    .chat_submit_geometry(layout.bounds(), viewport)
                    .is_some_and(|rect| rect.contains(p))
            {
                return mouse::Interaction::Pointer;
            }
            let bounds = layout.bounds();
            let (c, r) = self.cell_at(p, bounds);
            let before_scrollbar = self
                .scrollbar_geometry(bounds)
                .is_none_or(|(_, _, sb_x, _, _)| p.x < sb_x);
            let grid_top = bounds.y + self.metrics.padding;
            let grid_bottom = grid_top
                + self
                    .grid
                    .len()
                    .saturating_sub(usize::from(self.canvas.head)) as f32
                    * self.metrics.cell_h;
            let grid_left = bounds.x + self.metrics.padding + self.metrics.block_gutter_width();
            let over_grid = p.y >= grid_top && p.y < grid_bottom;
            if before_scrollbar
                && self.blocks.get(r).is_some_and(|block| {
                    let over_actions = block.actions && block.badge.is_some() && {
                        let card_inset = if self.block_compact {
                            BLOCK_CARD_COMPACT_INSET
                        } else {
                            BLOCK_CARD_INSET
                        };
                        let text_right =
                            bounds.x + bounds.width - self.metrics.padding - SCROLLBAR_WIDTH;
                        let (copy, more, _) = block_action_geometry(
                            text_right,
                            card_inset,
                            self.row_y(bounds, r),
                            self.metrics.cell_w,
                            self.metrics.cell_h,
                        );
                        copy.contains(p) || more.contains(p)
                    };
                    let over_unified_rail = unified_left_rail_hit(
                        self.terminal_mode,
                        p,
                        bounds,
                        grid_left,
                        over_grid,
                        block.selectable,
                        block.collapsed_summary.is_some(),
                        self.app_wheel_reporting,
                    );
                    block.collapsed_summary.is_some()
                        || over_actions
                        || over_unified_rail
                        || self.organism_toggle_at(p, bounds, viewport)
                        || (block.selectable && (c < block.header_end_col || self.shift))
                })
            {
                return mouse::Interaction::Pointer;
            }
            let state = tree.state.downcast_ref::<State>();
            if !self.shift
                && !self.ctrl
                && !self.alt
                && !state.dragging
                && !state.scrollbar_dragging
                && !state.published_presses.iter().any(|pressed| *pressed)
                && !self.selection.iter().any(Option::is_some)
                && self.link_cell_at_position(p, layout.bounds()).is_some()
                && self
                    .sandbox_projection
                    .is_some_and(|view| crate::codex_preview_input::sandbox_row_candidate(view, r))
                && self
                    .sandbox_child
                    .is_some_and(|child| crate::codex_preview::foreground_codex(child).is_some())
                && self.sandbox_projection.is_some_and(|view| {
                    crate::codex_preview_input::sandbox_uri(view, r, c).is_some()
                })
            {
                return mouse::Interaction::Pointer;
            }
            if self.image_at(p, layout.bounds(), viewport).is_some()
                || (self.ctrl_hover_active() && self.link_at_position(p, layout.bounds()).is_some())
            {
                return mouse::Interaction::Pointer;
            }
        }
        mouse::Interaction::default()
    }
}

impl<'a, Message, Renderer> From<TermWidget<'a, Message>>
    for Element<'a, Message, iced::Theme, Renderer>
where
    Renderer: text::Renderer<Font = iced::Font>
        + crate::media_texture::VideoRenderer
        + iced::advanced::image::Renderer<Handle = iced::advanced::image::Handle>
        + 'a,
    Message: 'a,
{
    fn from(w: TermWidget<'a, Message>) -> Self {
        Element::new(w)
    }
}

#[cfg(test)]
#[test]
fn kitty_sidebar_keeps_its_cell_span_and_snaps_after_display_scaling() {
    use iced::advanced::image::{FilterMethod, Handle};

    let placement = KittyRender {
        stream: None,
        handle: Handle::from_rgba(300, 200, vec![0; 300 * 200 * 4]),
        col: 79,
        row: 14,
        cols: 37,
        rows: 13,
        id: 49408,
        px_w: 300,
        px_h: 200,
    };
    for zoom in [0.85, 1.0, 1.25] {
        let cell = Size::new(8.4 * zoom, 16.8 * zoom);
        let (image, rect) = placement.raster(348.5, 338.25, cell);
        assert!(image.snap);
        assert_eq!(image.filter_method, FilterMethod::Linear);
        assert_eq!(image.handle.id(), placement.handle.id());
        assert_eq!(rect.x, 348.5 + 79.0 * cell.width);
        assert_eq!(rect.y, 338.25);
        assert_eq!(
            rect.size(),
            Size::new(37.0 * cell.width, 13.0 * cell.height)
        );
    }
}

#[cfg(test)]
mod focus_state_tests {
    use super::*;

    #[test]
    fn unfocused_resets_all_widget_local_input_ownership() {
        let mut state = State {
            terminal_mode: None,
            mode_epoch: 0,
            dragging: true,
            scrollbar_dragging: true,
            scrollbar_grab_offset: 0.0,
            selection_scroll_frame: None,
            published_presses: [true; 3],
            consumed_presses: [true; 3],
            last_click: Some((Instant::now(), 3, 2)),
            click_count: 3,
            scroll_accum: 0.75,
            alternate_generation: Some(1),
            pointer_modifiers: Some(iced::keyboard::Modifiers::ALT),
            wheel_alt: Some(true),
            summary_press: None,
            header_drag_press: None,
            link_press: None,
            image_press: None,
            organism_pointer: organism_block::Pointer::default(),
            body_geometry: None,
            body_frame: 0,
            body_walking: false,
        };
        assert!(state.reset_on_unfocused(&Event::Window(iced::window::Event::Unfocused)));
        assert!(!state.dragging);
        assert!(!state.scrollbar_dragging);
        assert_eq!(state.published_presses, [false; 3]);
        assert_eq!(state.consumed_presses, [false; 3]);
        assert!(state.last_click.is_none());
        assert_eq!(state.click_count, 0);
        assert_eq!(state.scroll_accum, 0.0);
        assert!(state.pointer_modifiers.is_none() && state.wheel_alt.is_none());
        assert!(state.summary_press.is_none());
        assert!(state.reset_on_unfocused(&Event::Window(iced::window::Event::Unfocused)));
        for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            assert!(!owns_mouse_release(
                &state.published_presses,
                state.dragging,
                state.scrollbar_dragging,
                button
            ));
        }
    }

    #[test]
    fn other_window_and_mouse_events_do_not_reset_a_continuous_gesture() {
        let mut state = State {
            dragging: true,
            published_presses: [true, false, false],
            click_count: 2,
            scroll_accum: 0.5,
            ..State::default()
        };
        for event in [
            Event::Window(iced::window::Event::Focused),
            Event::Mouse(mouse::Event::CursorMoved {
                position: Point::new(20.0, 30.0),
            }),
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        ] {
            assert!(!state.reset_on_unfocused(&event));
            assert!(state.dragging);
            assert!(state.published_presses[MouseButton::Left.slot()]);
            assert_eq!(state.click_count, 2);
            assert_eq!(state.scroll_accum, 0.5);
        }
    }
}

#[cfg(test)]
mod block_spacing_render_tests {
    use super::*;

    #[test]
    fn block_spacing_consumes_new_presses_without_selection_paste_or_app_gestures() {
        for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            let mut state = State {
                published_presses: [true; 3],
                dragging: true,
                ..State::default()
            };
            assert!(state.consume_spacer_press(button, true));
            assert!(!state.published_presses[button.slot()]);
            assert!(state.consumed_presses[button.slot()]);
            for other in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                if other != button {
                    assert!(state.published_presses[other.slot()]);
                }
            }
            assert!(!owns_mouse_release(
                &state.published_presses,
                state.dragging,
                false,
                button
            ));
            assert!(
                !state.consume_spacer_press(button, false),
                "real cells retain ordinary routing"
            );
        }
    }

    #[test]
    fn block_spacing_organism_and_card_geometry_follow_real_cells_at_every_density() {
        for columns in [13, 80] {
            for font_size in [8.0, 14.0, 24.0, 72.0] {
                for line_spacing in [0.8, 1.0, 1.5, 3.0] {
                    let mut terminal = crate::terminal::TerminalState::new(columns, 14);
                    for _ in 0..2 {
                        terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
                    }
                    terminal.process_input(b"\x1b]133;A\x07$ \x1b]133;B\x07");
                    let active = terminal.live_prompt_row().unwrap();
                    let raw_block = terminal.raw_row_id_at_absolute(active).unwrap();
                    let end = terminal.raw_row_id_at_absolute(active + 5).unwrap();
                    let theme = Theme::default();
                    let metrics = Metrics::new(font_size, line_spacing, 4.0, true);
                    let bounds = Rectangle {
                        x: 0.0,
                        y: 0.0,
                        width: columns as f32 * metrics.cell_w
                            + 2.0 * metrics.padding
                            + BLOCK_GUTTER_WIDTH
                            + SCROLLBAR_WIDTH,
                        height: 14.0 * metrics.cell_h + 2.0 * metrics.padding,
                    };
                    let dimensions =
                        metrics.grid_size(bounds.width - SCROLLBAR_WIDTH, bounds.height);
                    let mut body_y = None;
                    let mut pointer = organism_block::Pointer::default();
                    for compact in [false, true, false] {
                        let mut policy = crate::terminal::ProjectionPolicy::new();
                        policy.set_block_spacing(!compact);
                        let projection =
                            terminal.get_projected_viewport_with_policy(true, &policy, 0);
                        let top = projection.raw_row_view_bounds(raw_block).unwrap().0;
                        let bottom = projection.raw_row_view_bounds(end).unwrap().1;
                        let raw_cursor = terminal.get_cursor_pos();
                        let cursor = projection
                            .raw_to_view(
                                terminal
                                    .raw_cell_origin_at_absolute(
                                        terminal.scrollback_len() + raw_cursor.0,
                                        raw_cursor.1,
                                    )
                                    .unwrap(),
                            )
                            .unwrap();
                        let mut blocks =
                            vec![BlockPaintRow::default(); projection.row_view().len()];
                        for (index, block) in
                            blocks.iter_mut().enumerate().take(bottom + 1).skip(top)
                        {
                            block.card_group = Some(0);
                            block.card_kind = BlockCardKind::Active;
                            block.app_eligible = true;
                            block.card_top = index == top;
                            block.card_bottom = index == bottom;
                        }
                        let widget = TermWidget::<()>::new(
                            projection.row_view(),
                            (cursor.row, cursor.col),
                            true,
                            CursorShape::Block,
                            true,
                            &theme,
                            metrics,
                            iced::Font::MONOSPACE,
                            None,
                            None,
                            None,
                            None,
                            Vec::new(),
                            0,
                            projection.max_scroll_offset(),
                        )
                        .blocks(blocks)
                        .block_compact(compact)
                        .on_summary(projection.key(), |_| ())
                        .organism_body(
                            Some(OrganismBody {
                                status: String::new(),
                                explanation: String::new(),
                                life: "",
                                block: raw_block,
                                epoch: 1,
                                sprite: crate::organism::LivePresentation::passive_presence()
                                    .sprite,
                                walking_sprite:
                                    crate::organism::LivePresentation::passive_presence()
                                        .walking_sprite,
                                frame: 0,
                                wander: None,
                                bottom: false,
                                tone: None,
                            }),
                            None,
                            None,
                            |_| (),
                        );
                        assert_eq!(
                            metrics.grid_size(bounds.width - SCROLLBAR_WIDTH, bounds.height),
                            dimensions
                        );
                        let pos = Point::new(
                            metrics.padding
                                + BLOCK_GUTTER_WIDTH
                                + (cursor.col as f32 + 0.5) * metrics.cell_w,
                            metrics.padding + (cursor.row as f32 + 0.5) * metrics.cell_h,
                        );
                        assert_eq!(widget.cell_at(pos, bounds), (cursor.col, cursor.row));
                        let geometry = widget.organism_geometry(bounds, &bounds);
                        if columns == 13 {
                            assert!(geometry.is_none(), "narrow panes still fail closed");
                            continue;
                        }
                        let Some(geometry) = geometry else {
                            let active = block_card_segments(&widget.blocks)
                                .into_iter()
                                .find(|part| part.kind == BlockCardKind::Active)
                                .unwrap();
                            let card = widget.card_geometry(bounds, active).body;
                            let first_blank = widget.row_y(bounds, widget.cursor.0 + 1);
                            let required = (3.0 * metrics.cell_h + 8.0)
                                .max(jterm_core::reference_organism::SIZE);
                            assert!(card.y + card.height - 3.0 - first_blank < required,
                                "Only an insufficient verified blank suffix may reject this wide fixture: cols={columns} font={font_size} spacing={line_spacing} compact={compact} card={card:?} bounds={bounds:?} first_blank={first_blank} cursor=({}, {})", cursor.row, cursor.col);
                            continue;
                        };
                        // Keep the existing conservative cell-sized admission
                        // envelope; the drawn contour occupies a 64px square
                        // inside it and never enlarges the terminal grid.
                        assert_eq!(
                            geometry.rect.height,
                            (3.0 * metrics.cell_h + 8.0).max(jterm_core::reference_organism::SIZE)
                        );
                        assert_eq!(geometry.rect.width, 12.0 * metrics.cell_w + 14.0);
                        assert!(geometry.travel.includes(geometry.rect));
                        assert!(geometry.rect.y + 0.001 >= pos.y + metrics.cell_h * 0.5);
                        if let Some(previous) = body_y {
                            assert_eq!(
                                geometry.rect.y, previous,
                                "density never moves the live grid"
                            );
                        }
                        body_y = Some(geometry.rect.y);
                        let point = Some((geometry.rect.x + 1.0, geometry.rect.y + 1.0));
                        let edge = pointer.observe(Some(geometry), point, true, false);
                        assert_ne!(
                            edge,
                            Some(BodyEdge::Enter),
                            "reprojection is not pointer entry"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod mode_gesture_tests {
    use super::*;
    use crate::config::TerminalMode;
    use crate::test_renderer::{software_renderer, HeadlessRenderer};
    const MODES: [TerminalMode; 3] = [
        TerminalMode::Normal,
        TerminalMode::Block,
        TerminalMode::Chat,
    ];

    #[derive(Debug, Clone)]
    enum Output {
        Mouse(MouseInput),
        OwnedMouse(usize, MouseInput),
        Summary,
        Submit,
        CanvasScroll(f64, bool),
        CanvasPause,
    }

    #[test]
    fn chat_native_widget_capsules_enclose_cells_and_keep_width_when_clipped() {
        use crate::chat_mode::{ChatRole, ChatRow};
        for columns in [13, 80] {
            for font_size in [8.0, 14.0, 24.0, 72.0] {
                let theme = Theme::default();
                let metrics = Metrics::new(font_size, 1.2, 4.0, true);
                let bounds = Rectangle {
                    x: 13.0,
                    y: 17.0,
                    width: columns as f32 * metrics.cell_w
                        + 2.0 * metrics.padding
                        + metrics.block_gutter_width()
                        + SCROLLBAR_WIDTH,
                    height: 8.0 * metrics.cell_h + 2.0 * metrics.padding,
                };
                let segment = BlockCardSegment {
                    group: 1,
                    start_row: 1,
                    end_row: 3,
                    kind: BlockCardKind::Finished,
                    real_top: true,
                    real_bottom: true,
                    selected: false,
                    selection_active: false,
                    stripe: None,
                    stripe_strong: false,
                };
                let mut terminal = crate::terminal::TerminalState::new(columns, 8);
                terminal.process_batch(b"header\r\n$ echo\r\nwrap\r\n\r\noutput");
                let projection = terminal.get_projected_viewport(false);
                let mut rows = [ChatRow::default(); 8];
                for row in &mut rows[1..3] {
                    row.role = ChatRole::Command;
                    row.command_cols = Some(6);
                }
                rows[4].role = ChatRole::Output;
                let mut widget = fixture(&projection, &theme, TerminalMode::Chat, 0).chat_rows(
                    &rows,
                    Some(&projection),
                    None,
                );
                widget.metrics = metrics;
                let capsule = widget.card_geometry(bounds, segment);
                let output = widget.card_geometry(
                    bounds,
                    BlockCardSegment {
                        start_row: 4,
                        end_row: 5,
                        ..segment
                    },
                );
                assert_eq!(capsule.body.x, output.body.x, "one left reading edge");
                assert!(capsule.body.width < output.body.width);
                let grid_left = bounds.x + metrics.padding + metrics.block_gutter_width();
                for (row, occupied) in [(1, 6), (2, 4)] {
                    for column in 0..occupied {
                        let point = Point::new(
                            grid_left + (column as f32 + 0.5) * metrics.cell_w,
                            widget.row_y(bounds, row) + metrics.cell_h * 0.5,
                        );
                        assert!(capsule.body.contains(point), "native cell center is inside");
                        assert_eq!(widget.cell_at(point, bounds), (column, row));
                    }
                }

                // The visible final wrapped row is short. Its capsule still
                // uses the full command width retained by the projection.
                let mut long_terminal = crate::terminal::TerminalState::new(columns, 8);
                long_terminal.process_batch(
                    format!("header\r\n{}\r\noutput", "x".repeat(columns * 2 + 3)).as_bytes(),
                );
                let long_projection = long_terminal.get_projected_viewport(false);
                let mut long_rows = [ChatRow::default(); 8];
                for row in &mut long_rows[1..4] {
                    row.role = ChatRole::Command;
                    row.command_cols = Some(columns);
                }
                let mut long_widget = fixture(&long_projection, &theme, TerminalMode::Chat, 0)
                    .chat_rows(&long_rows, Some(&long_projection), None);
                long_widget.metrics = metrics;
                let whole = long_widget.card_geometry(
                    bounds,
                    BlockCardSegment {
                        end_row: 4,
                        ..segment
                    },
                );
                for (start_row, end_row, real_top, real_bottom) in [
                    (1, 4, true, true),
                    (3, 4, false, true),
                    (2, 3, false, false),
                ] {
                    let fragment = long_widget.card_geometry(
                        bounds,
                        BlockCardSegment {
                            start_row,
                            end_row,
                            real_top,
                            real_bottom,
                            ..segment
                        },
                    );
                    assert_eq!(fragment.body.x, whole.body.x);
                    assert_eq!(fragment.body.width, whole.body.width);
                    assert_eq!(fragment.body.x, output.body.x);
                    assert!(fragment.body.x >= bounds.x);
                    assert!(
                        fragment.body.x + fragment.body.width
                            <= block_chrome_right(bounds, metrics) + 0.001
                    );
                    assert!(fragment.body.y >= bounds.y);
                    assert!(
                        fragment.body.y + fragment.body.height <= bounds.y + bounds.height + 0.001
                    );
                    let limit = fragment.body.width.min(fragment.body.height) * 0.5;
                    for corner in [
                        fragment.radius.top_left,
                        fragment.radius.top_right,
                        fragment.radius.bottom_left,
                        fragment.radius.bottom_right,
                    ] {
                        assert!(corner >= 0.0 && corner <= limit);
                    }
                    if !real_top {
                        assert_eq!(fragment.radius.top_left, 0.0);
                        assert_eq!(fragment.radius.top_right, 0.0);
                    }
                    if !real_bottom {
                        assert_eq!(fragment.radius.bottom_left, 0.0);
                        assert_eq!(fragment.radius.bottom_right, 0.0);
                    }
                }
            }
        }
    }

    #[test]
    fn dock_presentation_keeps_prompt_visible_beyond_native_bounds_without_overscan() {
        use crate::chat_mode::{ChatRole, ChatRow};
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let mut rows = [ChatRow::default(); 8];
        for row in &mut rows[4..] {
            row.role = ChatRole::Composer;
        }
        let widget = fixture(&projection, &theme, TerminalMode::Block, 0)
            .chat_rows(&rows, Some(&projection), None)
            .shared_shell();
        assert!(!widget.canvas.head);
        let native = Rectangle::with_size(Size::new(600.0, 40.0));
        let input = Rectangle {
            y: widget.row_y(native, 4),
            height: 80.0,
            ..native
        };
        assert!(native.intersection(&input).is_none());
        let presented = widget.prompt_presentation_bounds(native, &input);
        assert_eq!(presented.intersection(&input), Some(input));
        let caret = Point::new(60.0, widget.row_y(presented, 5) + 1.0);
        assert!(presented.contains(caret) && input.contains(caret));
        assert_eq!(widget.cell_at(caret, presented).1, 5);
        assert_eq!(widget.row_y(native, 5), widget.row_y(presented, 5));
    }

    #[test]
    fn captured_selection_scrolls_without_more_pointer_motion() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let mut motion = crate::transcript_canvas::TranscriptCanvas::default();
        motion.reconcile(4, 100, 8, 80);
        let mut widget = fixture(&projection, &theme, TerminalMode::Block, 0).transcript_canvas(
            &motion,
            true,
            false,
            Output::CanvasScroll,
            || Output::CanvasPause,
        );
        widget.scrollback_len = 100;
        let mut retained = tree(&widget);
        retained.state.downcast_mut::<State>().dragging = true;
        let now = Instant::now();
        let point = Point::new(60.0, -30.0);
        send(
            &mut widget,
            &mut retained,
            Event::Window(iced::window::Event::RedrawRequested(now)),
            point,
        );
        let messages = send(
            &mut widget,
            &mut retained,
            Event::Window(iced::window::Event::RedrawRequested(
                now + std::time::Duration::from_millis(16),
            )),
            point,
        );
        assert!(messages.iter().any(|message| matches!(message, Output::CanvasScroll(rows, true) if *rows > 0.0 && *rows < 3.0)));
        assert!(messages
            .iter()
            .any(|message| matches!(message, Output::Mouse(MouseInput::Drag { .. }))));
        let messages = send(
            &mut widget,
            &mut retained,
            Event::Window(iced::window::Event::RedrawRequested(
                now + std::time::Duration::from_secs(20),
            )),
            Point::new(60.0, -10000.0),
        );
        assert!(messages.iter().any(|message| matches!(message, Output::CanvasScroll(rows, true) if *rows > 0.0 && *rows <= 7.2)));
        widget.canvas_position = Some(100.0);
        let (messages, redraw) = send_with_redraw(
            &mut widget,
            &mut retained,
            Event::Window(iced::window::Event::RedrawRequested(
                now + std::time::Duration::from_secs(21),
            )),
            point,
        );
        assert!(!messages
            .iter()
            .any(|message| matches!(message, Output::CanvasScroll(..))));
        assert_eq!(redraw, iced::window::RedrawRequest::Wait);
        retained.state.downcast_mut::<State>().dragging = false;
        let messages = send(
            &mut widget,
            &mut retained,
            Event::Window(iced::window::Event::RedrawRequested(
                now + std::time::Duration::from_millis(32),
            )),
            point,
        );
        assert!(!messages
            .iter()
            .any(|message| matches!(message, Output::CanvasScroll(..))));
    }

    #[test]
    fn canvas_native_widget_preserves_pixels_and_same_row_pointer_geometry() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let mut motion = crate::transcript_canvas::TranscriptCanvas::default();
        motion.reconcile(4, 100, 8, 80);
        motion.applied(4);
        motion.scroll(0.375, true, Instant::now());
        let mut widget = fixture(&projection, &theme, TerminalMode::Block, 0).transcript_canvas(
            &motion,
            true,
            false,
            Output::CanvasScroll,
            || Output::CanvasPause,
        );
        let mut retained = tree(&widget);
        let bounds = Rectangle::with_size(Size::new(600.0, 150.0));
        let point = Point::new(60.0, widget.row_y(bounds, 3) + 1.0);
        let pixel = send(
            &mut widget,
            &mut retained,
            Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Pixels { x: 0.0, y: 0.25 },
            }),
            point,
        );
        assert!(
            matches!(pixel.as_slice(), [Output::CanvasScroll(rows, true)] if (*rows - 0.25 / widget.metrics.cell_h as f64).abs() < 1e-7)
        );
        let press = send(&mut widget, &mut retained, press(), point);
        assert!(matches!(
            press.as_slice(),
            [
                Output::CanvasPause,
                Output::Mouse(MouseInput::Press { row: 3, .. })
            ]
        ));
        let row_y = widget.row_y(bounds, 3);
        let segment = BlockCardSegment {
            group: 1,
            start_row: 3,
            end_row: 5,
            kind: BlockCardKind::Finished,
            real_top: true,
            real_bottom: true,
            selected: false,
            selection_active: false,
            stripe: None,
            stripe_strong: false,
        };
        let card = widget.card_geometry(bounds, segment);
        assert!((card.body.y - (row_y + BLOCK_CARD_EDGE_GAP)).abs() < 1e-5);
    }

    #[test]
    fn canvas_native_widget_clips_overscan_to_grid_and_keeps_visible_hit_rows_exact() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let bounds = Rectangle::new(Point::new(13.0, 17.0), Size::new(600.0, 170.0));
        for fraction in [0.0, 0.375] {
            let mut motion = crate::transcript_canvas::TranscriptCanvas::default();
            motion.reconcile(4, 100, 8, 80);
            motion.applied(4);
            motion.scroll(fraction, true, Instant::now());
            let mut widget = fixture(&projection, &theme, TerminalMode::Block, 0)
                .transcript_canvas(&motion, true, false, Output::CanvasScroll, || {
                    Output::CanvasPause
                });
            widget.metrics.padding = 8.0;
            widget.metrics.cell_h = 20.0;
            let clip = widget.canvas_content_bounds(bounds);
            assert_eq!(clip.y, bounds.y + 8.0);
            assert_eq!(clip.height, 7.0 * 20.0);
            assert!(!clip.contains(Point::new(60.0, clip.y - 0.5)));
            let head = Rectangle {
                y: widget.row_y(bounds, 0),
                height: 20.0,
                ..clip
            };
            if fraction == 0.0 {
                assert!(head.intersection(&clip).is_none());
                assert_eq!(widget.cell_at(Point::new(60.0, clip.y + 0.5), bounds).1, 1);
            } else {
                let visible = head
                    .intersection(&clip)
                    .expect("fractional head is visible");
                assert!((visible.height - 7.5).abs() < 1e-5);
                assert_eq!(
                    widget
                        .cell_at(Point::new(60.0, visible.center_y()), bounds)
                        .1,
                    0
                );
            }
            for row in 1..7 {
                let p = Point::new(60.0, widget.row_y(bounds, row) + 1.0);
                assert!(clip.contains(p));
                assert_eq!(widget.cell_at(p, bounds).1, row);
            }
        }
    }

    #[test]
    fn codex_wheel_keeps_the_pane_background_through_both_moving_slices() {
        use iced_tiny_skia::core::renderer::Headless as _;

        let frame = |first: usize| {
            let mut terminal = crate::terminal::TerminalState::new(24, 8);
            terminal.process_batch(b"\x1b[?1049hheader\r\n");
            for n in first..first + 6 {
                terminal
                    .process_batch(format!("\x1b[48;2;40;80;120m  \x1b[0mline {n}\r\n").as_bytes());
            }
            terminal.process_batch(b"prompt");
            terminal.get_projected_viewport(true)
        };
        let (a, b) = (frame(1), frame(0));
        let theme = Theme::default();
        let size = Size::new(180, 104);
        let bounds = Rectangle::with_size(Size::new(size.width as f32, size.height as f32));
        let node = layout::Node::new(bounds.size());
        for (old, new, direction) in [(&a, &b, 1), (&b, &a, -1)] {
            for (wallpaper, opacity, background) in [
                (true, 1., None),
                (false, 0.5, Some((12, 24, 36))),
                (false, 1., None),
            ] {
                let mut motion = crate::codex_wheel::Motion::default();
                motion.arm(old, direction);
                motion.output(new);
                assert_eq!(motion.transition.as_ref().unwrap().band, 1..7);
                let widget = fixture(new, &theme, TerminalMode::Block, 0)
                    .shared_shell()
                    .wallpaper(wallpaper)
                    .opacity(opacity)
                    .dynamic_defaults(None, background, None)
                    .codex_wheel(Some(&motion));
                let mut renderer = software_renderer();
                widget.draw(
                    &tree(&widget),
                    &mut renderer,
                    &iced::Theme::Dark,
                    &renderer::Style::default(),
                    Layout::new(&node),
                    mouse::Cursor::Unavailable,
                    &bounds,
                );
                let pixels = renderer.screenshot(size, 1., Color::TRANSPARENT);
                let pixel = |x: usize, y: usize| &pixels[(size.width as usize * y + x) * 4..][..4];
                // Compare every scanline, including the old/new seam, with
                // the stationary header. Explicit RGB cells remain opaque.
                let paper = pixel(120, 8);
                assert_eq!(paper[3] == 0, wallpaper);
                for y in widget.row_y(bounds, 1) as usize..widget.row_y(bounds, 7) as usize {
                    assert_eq!(pixel(120, y), paper, "direction={direction}, y={y}");
                    assert_eq!(pixel(16, y), &[40, 80, 120, 255]);
                }
            }
        }
    }

    #[test]
    fn canvas_native_widget_requests_frames_only_during_motion() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let mut motion = crate::transcript_canvas::TranscriptCanvas::default();
        motion.reconcile(0, 100, 8, 80);
        let now = Instant::now();
        motion.scroll(3.0, false, now);
        let mut widget = fixture(&projection, &theme, TerminalMode::Block, 0).transcript_canvas(
            &motion,
            true,
            false,
            Output::CanvasScroll,
            || Output::CanvasPause,
        );
        let mut retained = tree(&widget);
        let event = Event::Window(iced::window::Event::RedrawRequested(now));
        let (messages, redraw) = send_with_redraw(
            &mut widget,
            &mut retained,
            event.clone(),
            Point::new(30.0, 20.0),
        );
        assert!(
            messages.is_empty(),
            "drawing must not synchronously invalidate its own layout"
        );
        assert_eq!(redraw, iced::window::RedrawRequest::NextFrame);
        motion.advance(now + std::time::Duration::from_secs(1));
        let mut settled = fixture(&projection, &theme, TerminalMode::Block, 0).transcript_canvas(
            &motion,
            true,
            false,
            Output::CanvasScroll,
            || Output::CanvasPause,
        );
        let (messages, redraw) =
            send_with_redraw(&mut settled, &mut retained, event, Point::new(30.0, 20.0));
        assert!(messages.is_empty());
        assert_eq!(redraw, iced::window::RedrawRequest::Wait);
    }

    fn fixture<'a>(
        projection: &'a crate::terminal::ProjectedViewport,
        theme: &'a Theme,
        mode: TerminalMode,
        epoch: u64,
    ) -> TermWidget<'a, Output> {
        let mut widget = TermWidget::new(
            projection.row_view(),
            (0, 0),
            true,
            CursorShape::Block,
            true,
            theme,
            Metrics::new(10.0, 1.0, 4.0, mode != TerminalMode::Normal),
            iced::Font::MONOSPACE,
            None,
            None,
            None,
            None,
            Vec::new(),
            0,
            0,
        )
        .interaction_mode(mode, epoch)
        .on_mouse(Output::Mouse)
        .on_summary(projection.key(), |_| Output::Summary);
        widget.app_mouse_full_grid = mode == TerminalMode::Normal;
        if mode != TerminalMode::Normal {
            widget.blocks = vec![BlockPaintRow::default(); projection.row_view().len()];
        }
        if mode == TerminalMode::Chat {
            widget.chat_projection = Some(projection);
        }
        widget
    }
    fn tree(widget: &TermWidget<'_, Output>) -> Tree {
        Tree::new(widget as &dyn Widget<Output, iced::Theme, HeadlessRenderer>)
    }
    fn diff(tree: &mut Tree, widget: &TermWidget<'_, Output>) {
        tree.diff(widget as &dyn Widget<Output, iced::Theme, HeadlessRenderer>);
    }
    fn send(
        widget: &mut TermWidget<'_, Output>,
        tree: &mut Tree,
        event: Event,
        point: Point,
    ) -> Vec<Output> {
        send_with_redraw(widget, tree, event, point).0
    }
    fn send_with_redraw(
        widget: &mut TermWidget<'_, Output>,
        tree: &mut Tree,
        event: Event,
        point: Point,
    ) -> (Vec<Output>, iced::window::RedrawRequest) {
        send_with_cursor(widget, tree, event, mouse::Cursor::Available(point))
    }
    fn send_with_cursor(
        widget: &mut TermWidget<'_, Output>,
        tree: &mut Tree,
        event: Event,
        cursor: mouse::Cursor,
    ) -> (Vec<Output>, iced::window::RedrawRequest) {
        let bounds = Rectangle::with_size(Size::new(600.0, 150.0));
        let node = layout::Node::new(bounds.size());
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        let renderer = software_renderer();
        <TermWidget<'_, Output> as Widget<Output, iced::Theme, HeadlessRenderer>>::update(
            widget,
            tree,
            &event,
            Layout::new(&node),
            cursor,
            &renderer,
            &mut iced::advanced::clipboard::Null,
            &mut shell,
            &bounds,
        );
        let redraw = shell.redraw_request();
        (messages, redraw)
    }
    fn press() -> Event {
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
    }
    fn release() -> Event {
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
    }
    fn moved(point: Point) -> Event {
        Event::Mouse(mouse::Event::CursorMoved { position: point })
    }
    #[test]
    fn captured_scrollbar_uses_motion_over_the_dock_and_returns_from_the_live_edge() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let bounds = Rectangle::with_size(Size::new(600.0, 150.0));
        for mode in MODES {
            for exact in [false, true] {
                let mut widget = fixture(&projection, &theme, mode, 0);
                widget.scrollback_len = 200;
                widget.scroll_offset = 100;
                widget.canvas_position = exact.then_some(100.0);
                widget.scrollbar_always = false;
                let (_, _, x, y, height) = widget.scrollbar_geometry(bounds).unwrap();
                let grab = Point::new(x + 1.0, y + height / 2.0);
                let mut retained = tree(&widget);
                send(&mut widget, &mut retained, press(), grab);
                assert!(retained.state.downcast_ref::<State>().scrollbar_dragging);

                let bottom = Point::new(grab.x, bounds.height + 30.0);
                for (position, cursor) in [
                    // A batch can end over the dock while the first delivered
                    // motion still carries an intermediate track position.
                    (grab, mouse::Cursor::Levitating(bottom)),
                    (bottom, mouse::Cursor::Unavailable),
                ] {
                    let events =
                        send_with_cursor(&mut widget, &mut retained, moved(position), cursor).0;
                    assert!(
                        matches!(
                            events.as_slice(),
                            [Output::Mouse(MouseInput::ScrollTo { offset: 0 })]
                                | [Output::Mouse(MouseInput::ScrollToExact { offset: 0.0 })]
                        ),
                        "{mode:?} {cursor:?}: {events:?}"
                    );
                }

                // Reaching the bottom hides the auto scrollbar. The original drag
                // still owns movement and can reverse direction before release.
                widget.scroll_offset = 0;
                widget.canvas_position = exact.then_some(0.0);
                assert!(widget.scrollbar_geometry(bounds).is_none());
                let top = Point::new(grab.x, -20.0);
                let events = send_with_cursor(
                    &mut widget,
                    &mut retained,
                    moved(top),
                    mouse::Cursor::Unavailable,
                )
                .0;
                assert!(
                    matches!(
                        events.as_slice(),
                        [Output::Mouse(MouseInput::ScrollTo { offset: 200 })]
                            | [Output::Mouse(MouseInput::ScrollToExact { offset: 200.0 })]
                    ),
                    "{mode:?}: {events:?}"
                );
                let released = send_with_cursor(
                    &mut widget,
                    &mut retained,
                    release(),
                    mouse::Cursor::Unavailable,
                )
                .0;
                assert!(released.is_empty());
                assert!(!retained.state.downcast_ref::<State>().scrollbar_dragging);
                let hover = send_with_cursor(
                    &mut widget,
                    &mut retained,
                    moved(bottom),
                    mouse::Cursor::Unavailable,
                )
                .0;
                assert!(hover.is_empty());
            }
        }
    }

    #[test]
    fn image_click_tracks_the_top_painted_handle_and_cancels_on_drag_or_replacement() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let image = || KittyRender {
            stream: None,
            handle: iced::advanced::image::Handle::from_rgba(1, 1, vec![255; 4]),
            col: 2,
            row: 1,
            cols: 12,
            rows: 4,
            id: 49408,
            px_w: 1,
            px_h: 1,
        };
        let mut widget =
            fixture(&projection, &theme, TerminalMode::Normal, 0).images(vec![image(), image()]);
        let bounds = Rectangle::with_size(Size::new(600.0, 150.0));
        let point = Point::new(35.0, 28.0);
        let mut retained = tree(&widget);
        let top = widget.images[1].handle.id();
        assert_eq!(
            widget.image_at(point, bounds, &bounds).unwrap().handle.id(),
            top
        );
        assert!(widget
            .image_at(Point::new(5., 28.), bounds, &bounds)
            .is_none());
        let clip = Rectangle {
            width: 30.,
            ..bounds
        };
        assert!(widget.image_at(point, bounds, &clip).is_none());
        send(&mut widget, &mut retained, press(), point);
        assert_eq!(
            retained.state.downcast_ref::<State>().image_press,
            Some((point, top, false))
        );
        let away = Point::new(46.0, 28.0);
        send(&mut widget, &mut retained, moved(away), away);
        assert!(retained.state.downcast_ref::<State>().image_press.is_none());
        widget.images[1] = image();
        assert_ne!(
            widget.image_at(point, bounds, &bounds).unwrap().handle.id(),
            top
        );
        widget.ctrl = true;
        let mut fresh = tree(&widget);
        send(&mut widget, &mut fresh, press(), point);
        assert!(matches!(
            fresh.state.downcast_ref::<State>().image_press,
            Some((_, _, true))
        ));
        let scroll = Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
        });
        send(&mut widget, &mut fresh, scroll, point);
        assert!(fresh.state.downcast_ref::<State>().image_press.is_none());
        widget.shift = true;
        assert!(widget.image_at(point, bounds, &bounds).is_none());
    }

    #[test]
    fn wrapped_link_click_waits_for_release_and_cancels_after_dragging() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let point = Point::new(50.0, 25.0);
        let bounds = Rectangle::with_size(Size::new(600.0, 150.0));
        for drag in [false, true] {
            let (col, row) =
                fixture(&projection, &theme, TerminalMode::Normal, 0).cell_at(point, bounds);
            let links = [crate::link::Link {
                group: Some((row.saturating_sub(1), 20)),
                location: None,
                line: row,
                col_start: 0,
                col_end: col + 1,
                link_type: crate::link::LinkType::Url,
                text: "https://example.org/wrapped".into(),
            }];
            let mut widget = fixture(&projection, &theme, TerminalMode::Normal, 0)
                .links(&links, projection.view_revision());
            widget.ctrl = true;
            let mut retained = tree(&widget);
            assert!(send(&mut widget, &mut retained, press(), point).is_empty());
            if drag {
                let farther = Point::new(point.x + 35.0, point.y);
                assert!(send(&mut widget, &mut retained, moved(farther), farther).is_empty());
            }
            let release = send(&mut widget, &mut retained, release(), point);
            if drag {
                assert!(release.is_empty());
            } else {
                assert!(matches!(
                    release.as_slice(),
                    [Output::Mouse(MouseInput::Press { link: true, .. })]
                ));
            }
        }
    }

    #[test]
    fn plain_local_file_click_never_opens_preview_while_ctrl_click_opens_on_release() {
        use crate::link::LinkType;

        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let point = Point::new(50.0, 25.0);
        let bounds = Rectangle::with_size(Size::new(600.0, 150.0));
        let (col, row) =
            fixture(&projection, &theme, TerminalMode::Normal, 0).cell_at(point, bounds);
        let links = [crate::link::Link {
            group: None,
            location: None,
            line: row,
            col_start: 0,
            col_end: col + 1,
            link_type: LinkType::FilePath,
            text: "./src/main.rs:12".into(),
        }];

        // Plain single-click must stay on ordinary press/release path and never emit link: true.
        let mut plain_widget = fixture(&projection, &theme, TerminalMode::Normal, 0)
            .links(&links, projection.view_revision());
        let mut plain_tree = tree(&plain_widget);
        let p = send(&mut plain_widget, &mut plain_tree, press(), point);
        assert!(matches!(
            p.as_slice(),
            [Output::Mouse(MouseInput::Press { link: false, .. })]
        ));
        let r = send(&mut plain_widget, &mut plain_tree, release(), point);
        assert!(matches!(
            r.as_slice(),
            [Output::Mouse(MouseInput::Release { .. })]
        ));

        // Ctrl+Click opens immediately on release without drag, and cancels if dragged.
        for drag in [false, true] {
            let mut ctrl_widget = fixture(&projection, &theme, TerminalMode::Normal, 0)
                .links(&links, projection.view_revision())
                .modifiers(false, false, true);
            let mut ctrl_tree = tree(&ctrl_widget);
            let p = send(&mut ctrl_widget, &mut ctrl_tree, press(), point);
            assert!(p.is_empty());
            if drag {
                let farther = Point::new(point.x + 35.0, point.y);
                let _ = send(&mut ctrl_widget, &mut ctrl_tree, moved(farther), farther);
            }
            let r = send(&mut ctrl_widget, &mut ctrl_tree, release(), point);
            assert_eq!(
                matches!(
                    r.as_slice(),
                    [Output::Mouse(MouseInput::Press {
                        link: true,
                        ctrl: true,
                        ..
                    })]
                ),
                !drag,
            );
        }
    }

    #[test]
    fn link_hint_requires_ctrl_hover_and_preserves_terminal_underlines() {
        let mut terminal = crate::terminal::TerminalState::new(40, 4);
        // Wide glyph, colored pair, concealed gap, plain pair, SGR double, plain pair.
        terminal.process_input("/a中\x1b[31mbc\x1b[0;8mx\x1b[0mde\x1b[4:2mf\x1b[0mgh".as_bytes());
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let links = [crate::link::Link {
            group: None,
            location: None,
            line: 0,
            col_start: 0,
            col_end: 12,
            link_type: crate::link::LinkType::FilePath,
            text: "/a中bcxdefgh".into(),
        }];
        let bounds = Rectangle::with_size(Size::new(600.0, 150.0));
        let draw = |ctrl, column: Option<usize>, held: bool| {
            let mut widget = fixture(&projection, &theme, TerminalMode::Block, 0)
                .links(&links, projection.view_revision())
                .modifiers(false, false, ctrl)
                .projection_available(!held)
                .paint_retained_projection(held);
            widget.metrics.cell_w = 8.5;
            let metrics = widget.metrics;
            let x = metrics.padding + metrics.block_gutter_width();
            let y = metrics.padding + metrics.cell_h - 2.0;
            let mut renderer = software_renderer();
            widget.paint_canvas_surface(
                &tree(&widget),
                &mut renderer,
                bounds,
                column.map_or(mouse::Cursor::Unavailable, |col| {
                    mouse::Cursor::Available(Point::new(
                        x + col as f32 * metrics.cell_w + 1.,
                        y - 3.,
                    ))
                }),
                (&bounds, bounds),
                None,
            );
            let mut lines = renderer
                .layers()
                .iter()
                .flat_map(|layer| &layer.quads)
                .filter(|(q, _)| q.bounds.height == 1.0 && q.bounds.y <= y)
                .map(|(q, color)| {
                    assert!(q.snap);
                    (
                        (q.bounds.x - x) / metrics.cell_w,
                        q.bounds.width / metrics.cell_w,
                        q.bounds.y - y,
                        *color,
                    )
                })
                .collect::<Vec<_>>();
            lines.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.total_cmp(&b.2)));
            lines
        };
        let plain = draw(false, Some(2), false);
        let geometry = |lines: &[(f32, f32, f32, Background)]| {
            lines
                .iter()
                .map(|&(col, width, dy, _)| (col, width, dy))
                .collect::<Vec<_>>()
        };
        assert_eq!(geometry(&plain), [(9., 1., -2.), (9., 1., 0.)]);
        assert_eq!(plain, draw(true, None, false));
        assert_eq!(plain, draw(true, Some(12), false));
        assert_eq!(plain, draw(true, Some(2), true));
        let hint = draw(true, Some(2), false);
        assert_eq!(
            geometry(&hint),
            [
                (0., 6., 0.),
                (7., 2., 0.),
                (9., 1., -2.),
                (9., 1., 0.),
                (10., 2., 0.)
            ]
        );
        assert!(hint
            .iter()
            .all(|line| line.3 == Background::Color(hovered_link_color())));
        assert_eq!(plain, draw(false, Some(2), false));
    }

    #[test]
    fn link_hover_affordance_requires_ctrl_only() {
        assert!(!ctrl_hover_eligible(false, false, false));
        assert!(ctrl_hover_eligible(true, false, false));
        assert!(!ctrl_hover_eligible(true, true, false));
        assert!(!ctrl_hover_eligible(true, false, true));
    }

    #[test]
    fn projection_unavailable_blocks_pointer_events_and_clears_retained_gestures() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let point = Point::new(30.0, 20.0);
        for mode in MODES {
            let mut widget = fixture(&projection, &theme, mode, 0);
            let mut retained = tree(&widget);
            let _ = send(&mut widget, &mut retained, press(), point);
            widget.projection_available = false;
            for event in [
                release(),
                press(),
                moved(point),
                Event::Mouse(mouse::Event::WheelScrolled {
                    delta: mouse::ScrollDelta::Lines { x: 0.0, y: 3.0 },
                }),
            ] {
                assert!(send(&mut widget, &mut retained, event, point).is_empty());
            }
            assert!(widget
                .link_at_position(point, Rectangle::with_size(Size::new(600.0, 150.0)))
                .is_none());
            widget.projection_available = true;
            // Recovery must not publish the release from a press accepted before failure.
            assert!(send(&mut widget, &mut retained, release(), point).is_empty());
            assert!(!send(&mut widget, &mut retained, press(), point).is_empty());
        }
    }

    fn owner(button: MouseButton, app: bool) -> crate::TerminalMouseGesture {
        crate::TerminalMouseGesture {
            session_id: 17,
            callback_identity: None,
            button,
            report_to_app: app,
            last_app_position: app.then_some(crate::pixel_mouse::ReportPosition::Cell(7, 2)),
            consumed: false,
        }
    }

    #[test]
    fn completed_command_click_keeps_card_action_but_drag_selects_raw_text() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        for drag in [false, true] {
            let mut widget = fixture(&projection, &theme, TerminalMode::Block, 0);
            widget.blocks[0].selectable = true;
            widget.blocks[0].header_end_col = 40;
            widget.blocks[0].zone_id = Some(7);
            let mut retained = tree(&widget);
            let point = Point::new(40.0, 10.0);
            assert!(matches!(
                send(&mut widget, &mut retained, press(), point).as_slice(),
                [Output::Mouse(MouseInput::Press {
                    block: Some(BlockMouseAction::Replace),
                    ..
                })]
            ));
            diff(&mut retained, &widget);
            if drag {
                let moved_to = Point::new(90.0, 10.0);
                assert!(matches!(
                    send(&mut widget, &mut retained, moved(moved_to), moved_to).as_slice(),
                    [
                        Output::Mouse(MouseInput::Press {
                            block: None,
                            col: 4,
                            ..
                        }),
                        Output::Mouse(MouseInput::Drag { .. })
                    ]
                ));
                assert!(matches!(
                    send(&mut widget, &mut retained, release(), moved_to).as_slice(),
                    [Output::Mouse(MouseInput::Release { .. })]
                ));
            } else {
                assert!(send(&mut widget, &mut retained, release(), point).is_empty());
            }
        }
    }

    #[test]
    fn command_drag_cannot_restart_after_focus_loss() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let mut widget = fixture(&projection, &theme, TerminalMode::Block, 0);
        widget.blocks[0].selectable = true;
        widget.blocks[0].header_end_col = 40;
        let mut retained = tree(&widget);
        let point = Point::new(40.0, 10.0);
        send(&mut widget, &mut retained, press(), point);
        send(
            &mut widget,
            &mut retained,
            Event::Window(iced::window::Event::Unfocused),
            point,
        );
        let moved_to = Point::new(90.0, 10.0);
        assert!(send(&mut widget, &mut retained, moved(moved_to), moved_to).is_empty());
        assert!(send(&mut widget, &mut retained, release(), moved_to).is_empty());
    }

    #[test]
    fn mode_switch_retires_ordinary_held_drag_and_release_but_same_mode_preserves_it() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let point = Point::new(40.0, 10.0);
        for before in MODES {
            for after in MODES {
                let mut old = fixture(&projection, &theme, before, 0);
                let mut retained = tree(&old);
                assert!(matches!(
                    send(&mut old, &mut retained, press(), point).as_slice(),
                    [Output::Mouse(MouseInput::Press { .. })]
                ));
                let mut next = fixture(&projection, &theme, after, u64::from(before != after));
                diff(&mut retained, &next);
                let motion = send(&mut next, &mut retained, moved(point), point);
                let up = send(&mut next, &mut retained, release(), point);
                if before == after {
                    assert!(matches!(
                        motion.as_slice(),
                        [Output::Mouse(MouseInput::Drag { .. })]
                    ));
                    assert!(matches!(
                        up.as_slice(),
                        [Output::Mouse(MouseInput::Release { .. })]
                    ));
                } else {
                    assert!(
                        motion.is_empty() && up.is_empty(),
                        "{before:?}->{after:?}: {motion:?}, {up:?}"
                    );
                }
                assert!(matches!(
                    send(&mut next, &mut retained, press(), point).as_slice(),
                    [Output::Mouse(MouseInput::Press { .. })]
                ));
                assert!(matches!(
                    send(&mut next, &mut retained, release(), point).as_slice(),
                    [Output::Mouse(MouseInput::Release { .. })]
                ));
            }
        }
    }

    #[test]
    fn mode_switch_epoch_retires_summary_even_without_an_intermediate_tree_diff() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let point = Point::new(40.0, 10.0);
        for middle in MODES {
            let summary = |epoch| {
                let mut widget = fixture(&projection, &theme, TerminalMode::Block, epoch);
                widget.blocks[0].collapsed_summary = Some(CollapsedSummaryPaint {
                    key: SyntheticRowKey {
                        zone_id: 1,
                        policy_revision: 1,
                    },
                    hidden_display_rows: 3,
                });
                widget
            };
            let mut old = summary(0);
            let mut retained = tree(&old);
            assert!(send(&mut old, &mut retained, press(), point).is_empty());
            let mut mode = TerminalMode::Block;
            let mut epoch = 0;
            let mut gestures = [None; 3];
            let mut clicks = crate::TerminalClickTracker::default();
            for next in [middle, TerminalMode::Block] {
                assert!(crate::change_terminal_interaction_mode(
                    &mut mode,
                    next,
                    &mut epoch,
                    &mut gestures,
                    &mut clicks
                )
                .is_empty());
            }
            // No render or diff occurred between the two app mode changes.
            let mut returned = summary(epoch);
            diff(&mut retained, &returned);
            let up = send(&mut returned, &mut retained, release(), point);
            if middle == TerminalMode::Block {
                assert!(matches!(up.as_slice(), [Output::Summary]));
            } else {
                assert!(up.is_empty());
                assert_eq!(epoch, 2);
            }
        }
    }

    #[test]
    fn mode_switch_submit_is_press_only_and_cannot_transfer_to_a_new_mode() {
        use crate::chat_mode::{ChatRole, ChatRow};
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let rows = [ChatRow {
            role: ChatRole::Composer,
            bottom: true,
            ..ChatRow::default()
        }];
        let mut old = fixture(&projection, &theme, TerminalMode::Chat, 0);
        old.chat_rows = &rows;
        old.blocks[0].host_spacer = true;
        old.on_chat_submit = Some(Box::new(|| Output::Submit));
        let bounds = Rectangle::with_size(Size::new(600.0, 150.0));
        let point = old.chat_submit_geometry(bounds, &bounds).unwrap().center();
        let mut retained = tree(&old);
        assert!(matches!(
            send(&mut old, &mut retained, press(), point).as_slice(),
            [Output::Submit]
        ));
        old.mode_epoch = 2;
        diff(&mut retained, &old);
        assert!(send(&mut old, &mut retained, release(), point).is_empty());
        assert!(matches!(
            send(&mut old, &mut retained, press(), point).as_slice(),
            [Output::Submit]
        ));
    }

    #[test]
    fn mode_switch_app_entry_balances_each_accepted_origin_button_once() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        terminal.process_batch(b"\x1b[?1000h\x1b[?1006h");
        for app in [false, true] {
            let mut gestures = [None; 3];
            for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                gestures[button.slot()] = Some(owner(button, app));
            }
            let mut clicks = crate::TerminalClickTracker::default();
            let mut mode = TerminalMode::Normal;
            let mut epoch = 0;
            assert!(crate::change_terminal_interaction_mode(
                &mut mode,
                TerminalMode::Normal,
                &mut epoch,
                &mut gestures,
                &mut clicks
            )
            .is_empty());
            assert!(gestures.iter().all(Option::is_some));
            assert_eq!(epoch, 0);
            let retired = crate::change_terminal_interaction_mode(
                &mut mode,
                TerminalMode::Block,
                &mut epoch,
                &mut gestures,
                &mut clicks,
            );
            assert!(clicks.cancelled);
            assert!(gestures.iter().all(Option::is_none));
            assert_eq!(retired.len(), 3);
            for (code, gesture) in retired.into_iter().enumerate() {
                assert_eq!(
                    gesture.session_id, 17,
                    "changing active pane cannot retarget retirement"
                );
                let report = crate::cancelled_terminal_mouse_report(
                    gesture,
                    &terminal,
                    iced::keyboard::Modifiers::default(),
                );
                if app {
                    assert_eq!(report, Some(format!("\x1b[<{code};8;3m").into_bytes()));
                } else {
                    assert!(report.is_none());
                }
                assert!(crate::cancelled_terminal_mouse_report(
                    crate::TerminalMouseGesture {
                        last_app_position: None,
                        ..gesture
                    },
                    &terminal,
                    iced::keyboard::Modifiers::default(),
                )
                .is_none());
                assert!(crate::cancelled_terminal_mouse_report(
                    crate::TerminalMouseGesture {
                        consumed: true,
                        ..gesture
                    },
                    &terminal,
                    iced::keyboard::Modifiers::default(),
                )
                .is_none());
                assert!(
                    crate::take_terminal_mouse_gesture(&mut gestures, 17, gesture.button).is_none()
                );
            }
            for next in [
                TerminalMode::Chat,
                TerminalMode::Normal,
                TerminalMode::Normal,
            ] {
                assert!(crate::change_terminal_interaction_mode(
                    &mut mode,
                    next,
                    &mut epoch,
                    &mut gestures,
                    &mut clicks
                )
                .is_empty());
            }
        }
    }

    #[test]
    fn mode_switch_and_unfocused_app_events_balance_once_in_either_order() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        terminal.process_batch(b"\x1b[?1000h\x1b[?1006h");
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let point = Point::new(40.0, 10.0);
        for focus_first in [false, true] {
            let mut old = fixture(&projection, &theme, TerminalMode::Normal, 0);
            let mut retained = tree(&old);
            assert!(matches!(
                send(&mut old, &mut retained, press(), point).as_slice(),
                [Output::Mouse(MouseInput::Press { .. })]
            ));
            let mut gestures = [Some(owner(MouseButton::Left, true)), None, None];
            let mut clicks = crate::TerminalClickTracker::default();
            let mut mode = TerminalMode::Normal;
            let mut epoch = 0;
            let mut retired = Vec::new();
            if focus_first {
                retired.extend(crate::retire_terminal_mouse_gestures(
                    &mut gestures,
                    &mut clicks,
                ));
            }
            retired.extend(crate::change_terminal_interaction_mode(
                &mut mode,
                TerminalMode::Chat,
                &mut epoch,
                &mut gestures,
                &mut clicks,
            ));
            if !focus_first {
                retired.extend(crate::retire_terminal_mouse_gestures(
                    &mut gestures,
                    &mut clicks,
                ));
            }
            let reports: Vec<_> = retired
                .into_iter()
                .filter_map(|gesture| {
                    crate::cancelled_terminal_mouse_report(
                        gesture,
                        &terminal,
                        iced::keyboard::Modifiers::default(),
                    )
                })
                .collect();
            assert_eq!(reports, [b"\x1b[<0;8;3m".to_vec()]);
            let mut next = fixture(&projection, &theme, mode, epoch);
            diff(&mut retained, &next);
            assert!(send(
                &mut next,
                &mut retained,
                Event::Window(iced::window::Event::Unfocused),
                point
            )
            .is_empty());
            assert!(send(&mut next, &mut retained, release(), point).is_empty());
        }
    }

    #[test]
    fn mode_switch_real_panes_wrapper_retires_app_owner_before_tree_replacement() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        terminal.process_batch(b"\x1b[?1000h\x1b[?1006h");
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let point = Point::new(40.0, 25.0);
        let build = |mode, epoch| -> Element<'_, Output, iced::Theme, HeadlessRenderer> {
            let panes = Element::new(fixture(&projection, &theme, mode, epoch));
            let bar =
                (mode == TerminalMode::Block).then(|| iced::widget::Space::new().height(10).into());
            iced::widget::container(crate::terminal_panes_body(bar, panes))
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        };
        let renderer = software_renderer();
        let send_composed = |element: &mut Element<'_, Output, iced::Theme, HeadlessRenderer>,
                             tree: &mut Tree,
                             event| {
            let bounds = Rectangle::with_size(Size::new(600.0, 150.0));
            let node = element.as_widget_mut().layout(
                tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, bounds.size()),
            );
            let mut messages = Vec::new();
            element.as_widget_mut().update(
                tree,
                &event,
                Layout::new(&node),
                mouse::Cursor::Available(point),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut messages),
                &bounds,
            );
            messages
        };
        for before in MODES {
            for after in MODES {
                if before == after {
                    continue;
                }
                let mut old = build(before, 0);
                let mut retained = Tree::new(old.as_widget());
                assert!(matches!(
                    send_composed(&mut old, &mut retained, press()).as_slice(),
                    [Output::Mouse(MouseInput::Press { .. })]
                ));
                let mut gestures = [Some(owner(MouseButton::Left, true)), None, None];
                let mut clicks = crate::TerminalClickTracker::default();
                let mut applied = before;
                let mut epoch = 0;
                // Production apply_config reducer runs before Iced can rebuild
                // Block's extra column or process old queued Drag/Release.
                let retired = crate::change_terminal_interaction_mode(
                    &mut applied,
                    after,
                    &mut epoch,
                    &mut gestures,
                    &mut clicks,
                );
                assert_eq!(retired.len(), 1);
                assert_eq!(
                    crate::cancelled_terminal_mouse_report(
                        retired[0],
                        &terminal,
                        iced::keyboard::Modifiers::default()
                    ),
                    Some(b"\x1b[<0;8;3m".to_vec())
                );
                assert!(gestures.iter().all(Option::is_none));
                // Iced drains an app message batch before rebuilding its tree.
                // Exercise the still-old real widget, then the production
                // owner gates that reject its queued motion and button-up.
                assert!(matches!(
                    send_composed(&mut old, &mut retained, moved(point)).as_slice(),
                    [Output::Mouse(MouseInput::Drag { .. })]
                ));
                assert!(gestures[MouseButton::Left.slot()].is_none());
                assert!(matches!(
                    send_composed(&mut old, &mut retained, release()).as_slice(),
                    [Output::Mouse(MouseInput::Release { .. })]
                ));
                assert!(
                    crate::take_terminal_mouse_gesture(&mut gestures, 17, MouseButton::Left)
                        .is_none()
                );
                let mut next = build(after, epoch);
                retained.diff(next.as_widget());
                assert!(send_composed(&mut next, &mut retained, moved(point)).is_empty());
                assert!(send_composed(&mut next, &mut retained, release()).is_empty());
                assert!(
                    crate::take_terminal_mouse_gesture(&mut gestures, 17, MouseButton::Left)
                        .is_none()
                );
            }
        }
    }
    #[test]
    fn pane_owner_swap_cannot_reuse_retained_widget_gesture() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let point = Point::new(40.0, 25.0);
        let build = |epoch| -> Element<'_, Output, iced::Theme, HeadlessRenderer> {
            iced::widget::container(crate::terminal_panes_body(
                None,
                Element::new(fixture(&projection, &theme, TerminalMode::Normal, epoch)),
            ))
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        };
        let renderer = software_renderer();
        let send = |element: &mut Element<'_, Output, iced::Theme, HeadlessRenderer>,
                    tree: &mut Tree,
                    event| {
            let bounds = Rectangle::with_size(Size::new(600.0, 150.0));
            let node = element.as_widget_mut().layout(
                tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, bounds.size()),
            );
            let mut messages = Vec::new();
            element.as_widget_mut().update(
                tree,
                &event,
                Layout::new(&node),
                mouse::Cursor::Available(point),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut messages),
                &bounds,
            );
            messages
        };
        let mut layout = crate::PaneTree::Split {
            axis: crate::Axis::Horizontal,
            children: vec![crate::PaneTree::Leaf(0), crate::PaneTree::Leaf(1)],
            ratios: vec![0.5, 0.5],
        };
        let mut old = build(0);
        let mut retained = Tree::new(old.as_widget());
        assert!(matches!(
            send(&mut old, &mut retained, press()).as_slice(),
            [Output::Mouse(MouseInput::Press { .. })]
        ));
        let capture = |layout: &crate::PaneTree| crate::TerminalPaneOwners {
            tab_id: Some(3),
            tree: crate::TerminalPaneOwner::capture(layout, &|index| Some(index + 17)),
        };
        let mut previous = Some(capture(&layout));
        let mut epoch = 0;
        let mut gestures = [Some(owner(MouseButton::Left, true)), None, None];
        let mut clicks = crate::TerminalClickTracker::default();
        crate::swap_sessions_in_tree(&mut layout, 0, 1);
        assert_eq!(layout.leaves(), vec![1, 0]);
        let retired = crate::change_terminal_pane_owners(
            &mut previous,
            capture(&layout),
            &mut epoch,
            &mut gestures,
            &mut clicks,
        );
        assert_eq!(retired.len(), 1);
        assert!(gestures.iter().all(Option::is_none));
        // The production swap keeps Iced's composition and mode unchanged,
        // but the callback at the retained first leaf now addresses session 1.
        let mut next = build(epoch);
        retained.diff(next.as_widget());
        assert!(
            send(&mut next, &mut retained, moved(point)).is_empty(),
            "old pane gesture was published by the replacement pane"
        );
        assert!(send(&mut next, &mut retained, release()).is_empty());
    }
    #[test]
    fn pane_owner_boundaries_retire_all_buttons_exactly_once_and_keep_noop_owners() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        terminal.process_batch(b"\x1b[?1000h\x1b[?1006h");
        let split = || crate::PaneTree::Split {
            axis: crate::Axis::Horizontal,
            children: vec![crate::PaneTree::Leaf(0), crate::PaneTree::Leaf(1)],
            ratios: vec![0.5, 0.5],
        };
        let capture = |tab_id, tree: &crate::PaneTree, ids: &[usize]| crate::TerminalPaneOwners {
            tab_id: Some(tab_id),
            tree: crate::TerminalPaneOwner::capture(tree, &|i| ids.get(i).copied()),
        };
        let initial = capture(3, &split(), &[17, 29]);
        for change in ["tab", "swap", "close", "zoom", "reparent", "axis"] {
            let mut next_tree = split();
            let next = match change {
                "tab" => capture(4, &next_tree, &[17, 29]),
                "swap" => {
                    crate::swap_sessions_in_tree(&mut next_tree, 0, 1);
                    capture(3, &next_tree, &[17, 29])
                }
                "close" => capture(3, &crate::PaneTree::Leaf(0), &[29]),
                "zoom" => capture(3, &crate::PaneTree::Leaf(0), &[17]),
                "reparent" => capture(
                    3,
                    &crate::PaneTree::Split {
                        axis: crate::Axis::Horizontal,
                        children: vec![next_tree],
                        ratios: vec![1.0],
                    },
                    &[17, 29],
                ),
                "axis" => {
                    if let crate::PaneTree::Split { axis, .. } = &mut next_tree {
                        *axis = crate::Axis::Vertical;
                    }
                    capture(3, &next_tree, &[17, 29])
                }
                _ => unreachable!(),
            };
            let mut previous = Some(initial.clone());
            let mut epoch = 0;
            let mut slots = [MouseButton::Left, MouseButton::Middle, MouseButton::Right]
                .map(|button| Some(owner(button, true)));
            let mut clicks = crate::TerminalClickTracker::default();
            let retired = crate::change_terminal_pane_owners(
                &mut previous,
                next.clone(),
                &mut epoch,
                &mut slots,
                &mut clicks,
            );
            let reports: Vec<_> = retired
                .into_iter()
                .map(|gesture| {
                    (
                        gesture.session_id,
                        crate::cancelled_terminal_mouse_report(
                            gesture,
                            &terminal,
                            iced::keyboard::Modifiers::default(),
                        )
                        .unwrap(),
                    )
                })
                .collect();
            assert_eq!(
                reports,
                [
                    (17, b"\x1b[<0;8;3m".to_vec()),
                    (17, b"\x1b[<1;8;3m".to_vec()),
                    (17, b"\x1b[<2;8;3m".to_vec())
                ],
                "{change}"
            );
            assert_eq!(epoch, 1);
            for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                assert!(crate::take_terminal_mouse_gesture(&mut slots, 17, button).is_none());
            }
            // A fresh accepted press after the boundary survives redraw/resize
            // and repeated synchronization at the same owner.
            slots[0] = Some(owner(MouseButton::Left, true));
            assert!(crate::change_terminal_pane_owners(
                &mut previous,
                next,
                &mut epoch,
                &mut slots,
                &mut clicks
            )
            .is_empty());
            assert!(slots[0].is_some());
            assert_eq!(epoch, 1);
        }
        // Ratios, sizes and same-tab keyboard focus are not identities. Session
        // index compaction must likewise preserve stable owners.
        let mut resized = split();
        if let crate::PaneTree::Split { ratios, .. } = &mut resized {
            *ratios = vec![0.3, 0.7];
        }
        assert_eq!(initial, capture(3, &resized, &[17, 29]));
        let mut previous = Some(initial.clone());
        let mut epoch = 0;
        let mut slots = [Some(owner(MouseButton::Left, false)), None, None];
        let mut clicks = crate::TerminalClickTracker::default();
        assert!(crate::change_terminal_pane_owners(
            &mut previous,
            initial,
            &mut epoch,
            &mut slots,
            &mut clicks
        )
        .is_empty());
        assert_eq!(epoch, 0);
        assert!(slots[0].is_some());
        let retired = crate::change_terminal_pane_owners(
            &mut previous,
            capture(4, &resized, &[17, 29]),
            &mut epoch,
            &mut slots,
            &mut clicks,
        );
        assert_eq!(retired.len(), 1);
        assert!(crate::cancelled_terminal_mouse_report(
            retired[0],
            &terminal,
            iced::keyboard::Modifiers::default()
        )
        .is_none());
        assert!(
            crate::take_terminal_mouse_gesture(&mut slots, 17, MouseButton::Left).is_none(),
            "retired local release must not reach selection copy"
        );
    }

    #[test]
    fn pane_owner_close_releases_before_identity_removal_without_touching_siblings() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        terminal.process_batch(b"\x1b[?1000h\x1b[?1006h");
        let mut slots = [
            Some(owner(MouseButton::Left, true)),
            Some(owner(MouseButton::Middle, true)),
            Some(owner(MouseButton::Right, true)),
        ];
        slots[1].as_mut().unwrap().session_id = 29;
        let mut clicks = crate::TerminalClickTracker::default();
        let retired = crate::retire_closing_terminal_mouse_gestures(17, &mut slots, &mut clicks);
        let reports: Vec<_> = retired
            .iter()
            .map(|&gesture| {
                (
                    gesture.session_id,
                    crate::cancelled_terminal_mouse_report(
                        gesture,
                        &terminal,
                        iced::keyboard::Modifiers::default(),
                    )
                    .unwrap(),
                )
            })
            .collect();
        assert_eq!(
            reports,
            [
                (17, b"\x1b[<0;8;3m".to_vec()),
                (17, b"\x1b[<2;8;3m".to_vec())
            ]
        );
        assert_eq!(slots[1].unwrap().session_id, 29);
        assert!(
            crate::retire_closing_terminal_mouse_gestures(17, &mut slots, &mut clicks).is_empty()
        );
        // Verify dispatch is still before both last-session and ordinary close
        // destruction. Behavioral byte/owner assertions above use the same reducer.
        let source = include_str!("main.rs");
        let close = source
            .split_once("    fn close_session(&mut self,")
            .unwrap()
            .1
            .split_once("    /// Reconcile every tab")
            .unwrap()
            .0;
        let finish = close
            .find("self.finish_cancelled_terminal_mouse_gesture(gesture)")
            .unwrap();
        assert!(finish < close.find("self.sessions.remove(index)").unwrap());
        assert!(finish < close.find("pty.stop_after_pending_input(").unwrap());
    }
    #[test]
    fn pane_owner_composed_tabs_close_zoom_and_swap_do_not_transfer_selection() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let point = Point::new(40.0, 25.0);
        let build = |ids: &[usize], epoch| -> Element<'_, Output, iced::Theme, HeadlessRenderer> {
            let mut panes = iced::widget::Row::new();
            for &id in ids {
                panes = panes.push(Element::new(
                    fixture(&projection, &theme, TerminalMode::Normal, epoch)
                        .on_mouse(move |input| Output::OwnedMouse(id, input)),
                ));
            }
            iced::widget::container(crate::terminal_panes_body(None, panes.into()))
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        };
        let renderer = software_renderer();
        let send = |element: &mut Element<'_, Output, iced::Theme, HeadlessRenderer>,
                    tree: &mut Tree,
                    event| {
            let bounds = Rectangle::with_size(Size::new(600.0, 150.0));
            let node = element.as_widget_mut().layout(
                tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, bounds.size()),
            );
            let mut messages = Vec::new();
            element.as_widget_mut().update(
                tree,
                &event,
                Layout::new(&node),
                mouse::Cursor::Available(point),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut messages),
                &bounds,
            );
            messages
        };
        let owners = |tab, ids: &[usize]| crate::TerminalPaneOwners {
            tab_id: Some(tab),
            tree: crate::TerminalPaneOwner::Split(
                true,
                ids.iter()
                    .map(|&id| crate::TerminalPaneOwner::Leaf(Some(id)))
                    .collect(),
            ),
        };
        for (tab, ids) in [
            (3, vec![29, 17]),
            (4, vec![41, 53]),
            (3, vec![29]),
            (3, vec![17]),
            (3, vec![17, 29]),
        ] {
            let mut old = build(&[17, 29], 0);
            let mut retained = Tree::new(old.as_widget());
            assert!(matches!(
                send(&mut old, &mut retained, press()).as_slice(),
                [Output::OwnedMouse(17, MouseInput::Press { .. })]
            ));
            let mut previous = Some(owners(3, &[17, 29]));
            let mut epoch = 0;
            let mut gestures = [Some(owner(MouseButton::Left, false)), None, None];
            let mut clicks = crate::TerminalClickTracker::default();
            let changed = tab != 3 || ids != [17, 29];
            let retired = crate::change_terminal_pane_owners(
                &mut previous,
                owners(tab, &ids),
                &mut epoch,
                &mut gestures,
                &mut clicks,
            );
            assert_eq!(retired.len(), usize::from(changed));
            let mut next = build(&ids, epoch);
            retained.diff(next.as_widget());
            let motion = send(&mut next, &mut retained, moved(point));
            let up = send(&mut next, &mut retained, release());
            if changed {
                assert!(motion.is_empty());
                assert!(up.is_empty());
                assert!(
                    crate::take_terminal_mouse_gesture(&mut gestures, 17, MouseButton::Left)
                        .is_none()
                );
            } else {
                assert!(matches!(
                    motion.as_slice(),
                    [Output::OwnedMouse(17, MouseInput::Drag { .. })]
                ));
                assert!(matches!(
                    up.as_slice(),
                    [Output::OwnedMouse(17, MouseInput::Release { .. })]
                ));
            }
            // New press/release after every redraw is still paired to the new
            // first pane, including the unchanged-owner/focus-click case.
            assert!(
                matches!(send(&mut next, &mut retained, press()).as_slice(), [Output::OwnedMouse(id, MouseInput::Press { .. })] if *id == ids[0])
            );
            assert!(
                matches!(send(&mut next, &mut retained, release()).as_slice(), [Output::OwnedMouse(id, MouseInput::Release { .. })] if *id == ids[0])
            );
        }
    }

    #[test]
    fn pane_owner_round_trip_retires_summary_without_intermediate_redraw() {
        let mut terminal = crate::terminal::TerminalState::new(80, 8);
        let projection = terminal.get_projected_viewport(false);
        let theme = Theme::default();
        let point = Point::new(40.0, 10.0);
        let summary = |epoch| {
            let mut widget = fixture(&projection, &theme, TerminalMode::Block, epoch);
            widget.blocks[0].collapsed_summary = Some(CollapsedSummaryPaint {
                key: SyntheticRowKey {
                    zone_id: 1,
                    policy_revision: 1,
                },
                hidden_display_rows: 3,
            });
            widget
        };
        let mut old = summary(0);
        let mut retained = tree(&old);
        assert!(send(&mut old, &mut retained, press(), point).is_empty());
        let owners = |id| crate::TerminalPaneOwners {
            tab_id: Some(id),
            tree: crate::TerminalPaneOwner::Leaf(Some(id)),
        };
        let mut previous = Some(owners(17));
        let mut epoch = 0;
        let mut slots = [None; 3];
        let mut clicks = crate::TerminalClickTracker::default();
        for id in [29, 17] {
            assert!(crate::change_terminal_pane_owners(
                &mut previous,
                owners(id),
                &mut epoch,
                &mut slots,
                &mut clicks
            )
            .is_empty());
        }
        assert_eq!(epoch, 2);
        let mut next = summary(epoch);
        diff(&mut retained, &next);
        assert!(send(&mut next, &mut retained, release(), point).is_empty());
    }
    #[test]
    fn pane_owner_nonalloc_match_equals_capture_for_tree_ids_and_zoom() {
        let split = |axis, children, ratios| crate::PaneTree::Split {
            axis,
            children,
            ratios,
        };
        let trees = vec![
            crate::PaneTree::Leaf(0),
            crate::PaneTree::Leaf(1),
            split(
                crate::Axis::Horizontal,
                vec![crate::PaneTree::Leaf(0), crate::PaneTree::Leaf(1)],
                vec![0.5, 0.5],
            ),
            split(
                crate::Axis::Horizontal,
                vec![crate::PaneTree::Leaf(0), crate::PaneTree::Leaf(1)],
                vec![0.2, 0.8],
            ),
            split(
                crate::Axis::Vertical,
                vec![crate::PaneTree::Leaf(0), crate::PaneTree::Leaf(1)],
                vec![0.5, 0.5],
            ),
            split(
                crate::Axis::Horizontal,
                vec![crate::PaneTree::Leaf(1), crate::PaneTree::Leaf(0)],
                vec![0.5, 0.5],
            ),
            split(
                crate::Axis::Horizontal,
                vec![
                    split(
                        crate::Axis::Vertical,
                        vec![crate::PaneTree::Leaf(0), crate::PaneTree::Leaf(1)],
                        vec![0.5, 0.5],
                    ),
                    crate::PaneTree::Leaf(2),
                ],
                vec![0.5, 0.5],
            ),
        ];
        let mut tabs = vec![None];
        for id in [3, 4] {
            for tree in &trees {
                let mut tab = crate::Tab::new(id, 0);
                tab.tree = tree.clone();
                tabs.push(Some(tab));
            }
        }
        let id_sets: &[&[usize]] = &[&[17, 29, 41], &[29, 17, 41], &[17], &[]];
        let mut snapshots = Vec::new();
        for tab in &tabs {
            for zoomed in [false, true] {
                for active in [0, 1, 9] {
                    for ids in id_sets {
                        snapshots.push(crate::TerminalPaneOwners::capture(
                            tab.as_ref(),
                            zoomed,
                            active,
                            &|i| ids.get(i).copied(),
                        ));
                    }
                }
            }
        }
        for tab in &tabs {
            for zoomed in [false, true] {
                for active in [0, 1, 9] {
                    for ids in id_sets {
                        let lookup = |i| ids.get(i).copied();
                        let captured = crate::TerminalPaneOwners::capture(
                            tab.as_ref(),
                            zoomed,
                            active,
                            &lookup,
                        );
                        for saved in &snapshots {
                            assert_eq!(
                                saved.matches(tab.as_ref(), zoomed, active, &lookup),
                                *saved == captured
                            );
                        }
                    }
                }
            }
        }
        // Removing a background session compacts indices without changing
        // visible stable IDs; neither the fast path nor capture can confuse it
        // with a new owner.
        let mut before = crate::Tab::new(3, 1);
        before.tree = split(
            crate::Axis::Horizontal,
            vec![crate::PaneTree::Leaf(1), crate::PaneTree::Leaf(2)],
            vec![0.5, 0.5],
        );
        let saved = crate::TerminalPaneOwners::capture(Some(&before), false, 1, &|i| {
            [5, 17, 29].get(i).copied()
        });
        let mut after = crate::Tab::new(3, 0);
        after.tree = trees[2].clone();
        assert!(saved.matches(Some(&after), false, 0, &|i| [17, 29].get(i).copied()));
    }
}

#[cfg(test)]
mod chat_card_action_tests {
    use super::*;

    fn chat_segment(kind: BlockCardKind) -> BlockCardSegment {
        BlockCardSegment {
            group: 1,
            start_row: 0,
            end_row: 1,
            kind,
            real_top: true,
            real_bottom: true,
            selected: false,
            selection_active: false,
            stripe: None,
            stripe_strong: false,
        }
    }

    #[test]
    fn chat_output_keeps_canvas_and_outcome_selection_hierarchy() {
        use crate::chat_mode::ChatRole;
        let foreground = Color::WHITE;
        let accent = Color::BLACK;
        for kind in [
            BlockCardKind::Finished,
            BlockCardKind::Failed,
            BlockCardKind::Unknown,
            BlockCardKind::Background,
            BlockCardKind::Active,
        ] {
            for hovered in [false, true] {
                let segment = chat_segment(kind);
                assert_eq!(
                    chat_card_visual(ChatRole::Output, segment, foreground, accent, hovered, 0.5),
                    block_card_visual(segment, foreground, accent, hovered, 0.5)
                );
            }
        }
        let segment = chat_segment(BlockCardKind::Finished);
        let output = chat_card_visual(ChatRole::Output, segment, foreground, accent, false, 1.0);
        assert_eq!(output.background, Color::TRANSPARENT);
        assert_eq!(output.border_width, 0.0);
        for role in [ChatRole::Command, ChatRole::Composer, ChatRole::Output] {
            for active in [false, true] {
                let selected = BlockCardSegment {
                    selected: true,
                    selection_active: active,
                    ..segment
                };
                assert_eq!(
                    chat_card_visual(role, selected, foreground, accent, false, 0.5),
                    block_card_visual(selected, foreground, accent, false, 0.5)
                );
            }
        }
    }

    #[test]
    fn chat_composer_has_distinct_accent_and_respects_background_opacity() {
        use crate::chat_mode::ChatRole;
        let segment = chat_segment(BlockCardKind::Active);
        for role in [ChatRole::Command, ChatRole::Composer] {
            let opaque = chat_card_visual(role, segment, Color::WHITE, Color::BLACK, false, 1.0);
            let half = chat_card_visual(role, segment, Color::WHITE, Color::BLACK, false, 0.5);
            let transparent =
                chat_card_visual(role, segment, Color::WHITE, Color::BLACK, false, 0.0);
            assert_eq!(half.background.a, opaque.background.a * 0.5);
            assert_eq!(transparent.background.a, 0.0);
            assert_eq!(half.border, opaque.border);
        }
        let composer = chat_card_visual(
            ChatRole::Composer,
            segment,
            Color::WHITE,
            Color::BLACK,
            false,
            1.0,
        );
        let command = chat_card_visual(
            ChatRole::Command,
            segment,
            Color::WHITE,
            Color::BLACK,
            false,
            1.0,
        );
        assert!(composer.border.a > command.border.a);
        assert_eq!(
            (composer.border.r, composer.border.g, composer.border.b),
            (0.0, 0.0, 0.0)
        );
    }

    #[test]
    fn chat_cards_only_claim_right_click_on_completed_cells() {
        for completed in [false, true] {
            for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                assert_eq!(
                    chat_card_mouse_action(button, completed),
                    (completed && button == MouseButton::Right).then_some(BlockMouseAction::Menu)
                );
            }
        }
    }
}

#[cfg(test)]
mod chat_capsule_geometry_tests {
    use super::*;
    #[test]
    fn chat_capsule_corners_share_native_contract_at_all_scales_and_clips() {
        use crate::chat_mode::ChatRole;
        for height in [0.0, 1.0, 8.0, 18.0, 32.0, 64.0] {
            for width in [0.0, 1.0, 8.0, 160.0] {
                for (role, radius) in [
                    (ChatRole::Command, 18.0_f32),
                    (ChatRole::Output, 16.0),
                    (ChatRole::Composer, 18.0),
                ] {
                    for top in [false, true] {
                        for bottom in [false, true] {
                            let r = chat_card_radius(role, width, height, top, bottom);
                            let limit = width.min(height) * 0.5;
                            let round = radius.min(limit);
                            let tail = 5.0_f32.min(limit);
                            assert_eq!(
                                r.top_left,
                                if !top {
                                    0.0
                                } else if role == ChatRole::Output {
                                    tail
                                } else {
                                    round
                                }
                            );
                            assert_eq!(r.top_right, if top { round } else { 0.0 });
                            assert_eq!(r.bottom_left, if bottom { round } else { 0.0 });
                            assert_eq!(r.bottom_right, if bottom { round } else { 0.0 });
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod alternate_wheel_tests {
    use super::*;
    #[test]
    fn bounded_app_wheel_reuses_fraction_and_retires_only_route_boundaries() {
        let mut state = State::default();
        state.sync_alternate_generation(Some(1));
        assert_eq!(accumulated_app_wheel(&mut state.scroll_accum, 0.6), None);
        state.sync_alternate_generation(Some(1));
        assert!((state.scroll_accum - 0.6).abs() < 0.001);
        assert_eq!(
            accumulated_app_wheel(&mut state.scroll_accum, 0.6),
            Some((true, 1))
        );
        state.sync_alternate_generation(Some(2));
        assert_eq!(state.scroll_accum, 0.0);
        assert_eq!(
            accumulated_app_wheel(&mut state.scroll_accum, f32::MAX),
            Some((true, 64))
        );
        assert_eq!(
            accumulated_app_wheel(&mut state.scroll_accum, -f32::MAX),
            Some((false, 64))
        );
        assert!(state.scroll_accum.is_finite());
        state.scroll_accum = 0.75;
        let local = alternate_wheel_generation(Some(2), true, false, true);
        assert_eq!(local, None);
        state.sync_alternate_generation(local);
        assert_eq!(state.scroll_accum, 0.0);
        accumulated_app_wheel(&mut state.scroll_accum, 0.75);
        state.sync_alternate_generation(alternate_wheel_generation(Some(2), false, false, true));
        assert_eq!(state.scroll_accum, 0.0);
        assert_eq!(alternate_wheel_generation(Some(2), false, true, true), None);
        assert_eq!(
            alternate_wheel_generation(Some(2), false, false, false),
            None
        );
    }
}

#[cfg(test)]
mod forwarded_wheel_modifier_tests {
    use super::*;
    #[test]
    fn alt_binding_changes_retire_only_fractional_reports() {
        let mut state = State::default();
        for alt in [false, true, false] {
            state.sync_app_wheel_alt(Some(alt));
            assert_eq!(accumulated_app_wheel(&mut state.scroll_accum, 0.6), None);
        }
        state.sync_app_wheel_alt(Some(true));
        assert_eq!(accumulated_app_wheel(&mut state.scroll_accum, 0.6), None);
        assert_eq!(
            accumulated_app_wheel(&mut state.scroll_accum, 0.5),
            Some((true, 1))
        );
        state.sync_app_wheel_alt(None);
        assert_eq!(state.scroll_accum, 0.0);
        // An alternate-scroll route has no Alt mouse binding to change.
        state.scroll_accum = 0.6;
        state.sync_app_wheel_alt(None);
        assert_eq!(
            accumulated_app_wheel(&mut state.scroll_accum, 0.5),
            Some((true, 1))
        );
    }
}

#[cfg(test)]
mod p06_frozen_cluster_renderer_tests {
    use super::*;
    use crate::terminal::TerminalState;
    use crate::test_renderer::{software_renderer, HeadlessRenderer};
    use iced::advanced::graphics::{text::Text as PaintedText, Viewport};
    fn draw(
        view: &crate::terminal::ProjectedViewport,
        annotated: bool,
        available: bool,
        retained: bool,
    ) -> (Vec<PaintedText>, tiny_skia::Pixmap) {
        let theme = Theme::default();
        let mut widget: TermWidget<'_, ()> = TermWidget::new(
            view.row_view(),
            (0, 0),
            false,
            CursorShape::Block,
            false,
            &theme,
            Metrics::new(24., 1., 4., false),
            iced::Font::MONOSPACE,
            None,
            None,
            None,
            None,
            Vec::new(),
            0,
            0,
        )
        .projection_available(available)
        .paint_retained_projection(retained)
        .blink_on(false);
        if annotated {
            widget = widget.native_projection(view);
        }
        let mut renderer = software_renderer();
        let tree = Tree::new(&widget as &dyn Widget<(), iced::Theme, HeadlessRenderer>);
        let node = iced::advanced::layout::Node::new(Size::new(260., 80.));
        let bounds = Rectangle::new(Point::ORIGIN, Size::new(260., 80.));
        <TermWidget<'_, ()> as Widget<(), iced::Theme, HeadlessRenderer>>::draw(
            &widget,
            &tree,
            &mut renderer,
            &iced::Theme::Dark,
            &renderer::Style::default(),
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &bounds,
        );
        let texts = renderer
            .layers()
            .iter()
            .flat_map(|layer| {
                layer
                    .text
                    .iter()
                    .flat_map(|item| item.as_slice().iter().cloned())
            })
            .collect();
        let mut pixels = tiny_skia::Pixmap::new(260, 80).unwrap();
        let mut mask = tiny_skia::Mask::new(260, 80).unwrap();
        renderer.draw(
            &mut pixels.as_mut(),
            &mut mask,
            &Viewport::with_physical_size(Size::new(260, 80), 1.),
            &[bounds],
            Color::TRANSPARENT,
        );
        (texts, pixels)
    }
    fn cached(texts: &[PaintedText]) -> Vec<(&str, Rectangle, Rectangle, text::Shaping)> {
        texts
            .iter()
            .filter_map(|t| {
                if let PaintedText::Cached {
                    content,
                    bounds,
                    clip_bounds,
                    shaping,
                    ..
                } = t
                {
                    Some((content.as_str(), *bounds, *clip_bounds, *shaping))
                } else {
                    None
                }
            })
            .collect()
    }
    #[test]
    #[ignore = "requires jterm_engine with native Frost text resize"]
    fn native_resize_keeps_rendered_clusters_in_live_and_transferred_rows() {
        use crate::terminal::{NativeGraphemeLayout, SelectionMode};
        let visible = "e\u{301}👩\u{200d}💻";
        let line = format!("{visible}\x1b[8m👍🏽\x1b[0mX");
        let mut t = TerminalState::new(12, 3);
        assert!(t.enable_native_grapheme_layout(NativeGraphemeLayout::ReversibleWrap));
        t.process_input(format!("{line}\r\n{line}\r\nend").as_bytes());
        let held = t.get_projected_viewport(true);
        t.on_resize(10, 2);
        assert!(t.normalize_scrollback_width());
        assert_eq!(
            t.native_grapheme_copy_columns(0, 0..3, 64).unwrap(),
            visible
        );
        assert_eq!(
            t.native_grapheme_copy_columns(1, 0..3, 64).unwrap(),
            visible
        );
        t.set_scroll_offset(1);
        let view = t.get_projected_viewport(true);
        let (texts, pixels) = draw(&view, true, true, false);
        let calls = cached(&texts);
        for cluster in ["e\u{301}", "👩\u{200d}💻"] {
            assert_eq!(calls.iter().filter(|(s, ..)| *s == cluster).count(), 2);
        }
        assert!(!calls.iter().any(|(s, ..)| s.contains('👍')));
        assert!(pixels.data().as_chunks::<4>().0.iter().any(|p| p[3] > 0));
        t.start_selection_in_projection(&view, (0, 0), SelectionMode::Normal);
        t.update_selection_in_projection(&view, (0, 2));
        assert_eq!(t.copy_selection().as_deref(), Some(visible));
        t.set_scroll_offset(0);
        t.on_resize(2, 2);
        t.on_resize(12, 3);
        assert_eq!(
            t.native_grapheme_copy_columns(1, 0..3, 64).unwrap(),
            "e\u{301}  "
        );
        assert_eq!(held.native_cluster_text(0, 1), Some("👩\u{200d}💻"));
        assert_eq!(view.native_cluster_text(1, 1), Some("👩\u{200d}💻"));
    }

    #[test]
    fn stable_clusters_reach_actual_iced_shaper_once_with_fixed_head_tail_geometry() {
        for (name, text, width) in [
            ("combining", "e\u{301}", 1usize),
            ("zwj", "👩\u{200d}💻", 2),
            ("skin", "👍🏽", 2),
        ] {
            let mut terminal = TerminalState::new(12, 2);
            assert!(terminal.enable_native_grapheme_model());
            terminal.process_input(format!("{text}X").as_bytes());
            let view = terminal.get_projected_viewport(true);
            let (texts, pixels) = draw(&view, true, true, false);
            let calls = cached(&texts);
            let cluster: Vec<_> = calls
                .iter()
                .filter(|(content, ..)| *content == text)
                .collect();
            assert_eq!(cluster.len(), 1);
            let (_, bounds, clip, shaping) = cluster[0];
            assert_eq!(*shaping, text::Shaping::Advanced);
            assert!((bounds.width - 14.4 * width as f32).abs() < 0.01);
            assert!((clip.width - 14.4 * width as f32).abs() < 0.01);
            assert_eq!(clip.x, 4.);
            let x = calls.iter().find(|(content, ..)| *content == "X").unwrap();
            assert!((x.1.x - (4. + 14.4 * width as f32)).abs() < 0.01);
            assert_eq!(
                calls
                    .iter()
                    .filter(|(content, ..)| !content.is_empty())
                    .count(),
                2,
                "no scalar or tail duplicate emission"
            );
            let (legacy, _) = draw(&view, false, true, false);
            assert!(!cached(&legacy).iter().any(|(content, ..)| *content == text));
            let (blocked, _) = draw(&view, true, false, false);
            assert!(
                blocked.is_empty(),
                "stale gate must suppress all draw calls"
            );
            terminal.process_input(b"\rREPLACED");
            let (held, _) = draw(&view, true, false, true);
            assert!(
                cached(&held).iter().any(|(content, ..)| *content == text),
                "retained frame consumes its own frozen annotation"
            );
            assert!(pixels.data().as_chunks::<4>().0.iter().any(|p| p[3] > 0));
            if let Some(out) = std::env::var_os("FROST_P06_RENDER_OUT") {
                let out = std::path::PathBuf::from(out);
                std::fs::create_dir_all(&out).unwrap();
                image::save_buffer(
                    out.join(format!("{name}.png")),
                    pixels.data(),
                    260,
                    80,
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
            println!("FROST_P06_RENDER fixture={name} cluster_calls=1 span={width} advanced=true next_x={} stale_blocked=true held_original=true",x.1.x);
        }
    }
    #[test]
    fn cluster_paint_keeps_conceal_blink_color_and_default_scalar_boundaries() {
        for (name, prefix) in [("conceal", "\x1b[8m"), ("blink", "\x1b[5m")] {
            let mut t = TerminalState::new(12, 2);
            assert!(t.enable_native_grapheme_model());
            t.process_input(format!("{prefix}e\u{301}\x1b[0mX").as_bytes());
            let view = t.get_projected_viewport(true);
            let (texts, _) = draw(&view, true, true, false);
            assert!(
                !cached(&texts).iter().any(|(text, ..)| *text == "e\u{301}"),
                "{name} must hide whole original cluster"
            );
            assert!(cached(&texts).iter().any(|(text, ..)| *text == "X"));
        }
        let mut t = TerminalState::new(12, 2);
        assert!(t.enable_native_grapheme_model());
        t.process_input("\x1b[31;4me\u{301}\x1b[0mX".as_bytes());
        let view = t.get_projected_viewport(true);
        let (texts, _) = draw(&view, true, true, false);
        let color = texts
            .iter()
            .find_map(|t| {
                if let PaintedText::Cached { content, color, .. } = t {
                    (content == "e\u{301}").then_some(*color)
                } else {
                    None
                }
            })
            .unwrap();
        assert!(color.r > color.g && color.r > color.b);
        let mut legacy = TerminalState::new(12, 2);
        legacy.process_input("e\u{301}X".as_bytes());
        let view = legacy.get_projected_viewport(true);
        assert!(!view.has_native_clusters());
        let (texts, _) = draw(&view, true, true, false);
        assert!(!cached(&texts).iter().any(|(text, ..)| *text == "e\u{301}"));
    }
}
