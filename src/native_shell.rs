//! Native Iced binding for the family's measured workspace contract.
//! The terminal widget remains the sole PTY, selection and IME input owner.

use super::*;
use crate::glass_profile::{self as shell, color};
use crate::reference_icon::{icon as vector_icon, local_icon, Icon, LocalIcon};
use iced::widget::{column, opaque};

pub(crate) const CONTENT_TOP: f32 = crate::native_viewport::CONTENT_TOP;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum InspectorTab {
    #[default]
    Agent,
    Context,
    Files,
    Changes,
    Run,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContextCopyKind {
    Directory,
    Command,
}

#[derive(Clone, Debug)]
pub(crate) enum ContextCopy {
    Directory { session_id: usize, expected: String },
    Command { session_id: usize, expected: String },
}

impl ContextCopy {
    pub(crate) fn kind(&self) -> ContextCopyKind {
        match self {
            ContextCopy::Directory { .. } => ContextCopyKind::Directory,
            ContextCopy::Command { .. } => ContextCopyKind::Command,
        }
    }
}

fn context_copy_value(
    expected_session: usize,
    active_session: usize,
    private: bool,
    remote: bool,
    expected: &str,
    current: Option<String>,
) -> Option<String> {
    current.filter(|current| {
        expected_session == active_session && !private && !remote && current == expected
    })
}

fn rgb(value: [u8; 3]) -> Color {
    shell::rgba(value, 1.0)
}

/// How long a command that just took the prompt keeps its input strip. Most
/// commands print the next prompt well within this, so one Enter no longer
/// collapses the input, grows the PTY and shrinks it back a frame later.
/// Longer commands get the full native pane once it passes.
pub(crate) const INPUT_DOCK_HOLD: std::time::Duration = std::time::Duration::from_millis(300);

/// The active prompt's last docked input. `generation` is set once a command
/// takes the prompt; only the expiry message of that generation ends the hold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InputDockHold {
    pub session_id: usize,
    pub metrics: crate::native_input_surface::DockMetrics,
    pub generation: Option<u64>,
}

/// Live status dot: a calm green distinct from command success stripes.
pub(crate) fn header_live() -> Color {
    Color::from_rgb8(74, 222, 128)
}
pub(crate) fn header_accent() -> Color {
    rgb(color::ACCENT)
}
pub(crate) fn header_danger() -> Color {
    Color::from_rgb8(248, 113, 113)
}
pub(crate) fn header_warning() -> Color {
    Color::from_rgb8(251, 191, 36)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadingHeaderStatusTone {
    LiveOk,
    Running,
    Failed,
    Reading,
}

/// Semantic tone for the status dot inside `block_reading_header`.
pub(crate) fn reading_header_status_tone(
    reading: bool,
    running: bool,
    target_failed: bool,
) -> ReadingHeaderStatusTone {
    if running {
        ReadingHeaderStatusTone::Running
    } else if target_failed {
        ReadingHeaderStatusTone::Failed
    } else if reading {
        ReadingHeaderStatusTone::Reading
    } else {
        ReadingHeaderStatusTone::LiveOk
    }
}

/// Theme-safe, >= 4.5 WCAG contrast status dot color for `block_reading_header`.
pub(crate) fn reading_header_status_dot_color(
    tone: ReadingHeaderStatusTone,
    surface: Color,
    text: Color,
) -> Color {
    let raw = match tone {
        ReadingHeaderStatusTone::LiveOk => header_live(),
        ReadingHeaderStatusTone::Running => header_warning(),
        ReadingHeaderStatusTone::Failed => header_danger(),
        ReadingHeaderStatusTone::Reading => header_accent(),
    };
    crate::theme::legible_accent(raw, surface, text)
}

/// Rounded status pill in the workspace header.
pub(crate) fn header_pill_style(
    reading: bool,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    move |theme, status| {
        let hovered = matches!(status, button::Status::Hovered);
        let pressed = matches!(status, button::Status::Pressed);
        let bg = if pressed {
            rgb(color::ACCENT).scale_alpha(0.28)
        } else if reading {
            rgb(color::ACCENT).scale_alpha(if hovered { 0.22 } else { 0.13 })
        } else {
            shell::rgba(
                if hovered {
                    color::ACCENT_PALE
                } else {
                    color::CONTROL_SURFACE
                },
                theme.palette().background.a,
            )
        };
        button::Style {
            background: Some(bg.into()),
            text_color: rgb(color::CHROME_TEXT),
            border: iced::Border {
                color: if pressed {
                    rgb(color::ACCENT).scale_alpha(0.84)
                } else if reading || hovered {
                    rgb(color::ACCENT).scale_alpha(0.58)
                } else {
                    rgb(color::CONTROL_BORDER)
                },
                width: 1.0,
                radius: 999.0.into(),
            },
            ..Default::default()
        }
    }
}

/// High-contrast accent pill for the `↓ N new` unread Go Live button so unseen
/// completions stand out cleanly beside the Reading status pill.
pub(crate) fn header_unread_pill_style(
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    move |_theme, status| {
        let hovered = matches!(status, button::Status::Hovered);
        let pressed = matches!(status, button::Status::Pressed);
        let fill_alpha = if pressed {
            0.38
        } else if hovered {
            0.30
        } else {
            0.22
        };
        button::Style {
            background: Some(rgb(color::ACCENT).scale_alpha(fill_alpha).into()),
            text_color: rgb(color::CHROME_TEXT),
            border: iced::Border {
                color: rgb(color::ACCENT).scale_alpha(if pressed {
                    0.92
                } else if hovered {
                    0.85
                } else {
                    0.76
                }),
                width: 1.0,
                radius: 999.0.into(),
            },
            ..Default::default()
        }
    }
}

/// 1-click Bookmark toggle (`☆` / `★`) style in `block_reading_header`.
/// Bookmarked state uses crisp amber accent ink + border against the dark glass
/// header; unbookmarked matches the standard outlined header controls.
pub(crate) fn header_bookmark_style(
    bookmarked: bool,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    move |theme, status| {
        if !bookmarked {
            return header_outlined_style()(theme, status);
        }
        let hovered = matches!(status, button::Status::Hovered);
        let pressed = matches!(status, button::Status::Pressed);
        let amber = header_warning();
        let fill_alpha = if pressed {
            0.32
        } else if hovered {
            0.24
        } else {
            0.16
        };
        button::Style {
            background: Some(amber.scale_alpha(fill_alpha).into()),
            text_color: amber,
            border: iced::Border {
                color: amber.scale_alpha(if pressed {
                    0.92
                } else if hovered {
                    0.82
                } else {
                    0.66
                }),
                width: 1.0,
                radius: shell::CONTROL_RADIUS.into(),
            },
            ..Default::default()
        }
    }
}

/// Collapse the expanded reading controls (`↓ N new`, Back, Forward, Bookmark,
/// Details, Review) into the compact Actions menu before narrow or zoomed-font
/// headers can squeeze or clip the workspace title.
pub(crate) fn block_reading_header_compact(header_width: f32, chrome_font_size: f32) -> bool {
    let scale = (chrome_font_size / 14.0).max(1.0);
    header_width < 780.0 * scale
}

/// Font-scaled width reserved for the optional reading header controls when
/// budgeting the workspace title in the same row.
pub(crate) fn block_reading_header_reserved_width(
    has_reading: bool,
    compact: bool,
    expanded: bool,
    has_unseen: bool,
    has_selection: bool,
    has_compact_actions: bool,
    chrome_font_size: f32,
) -> f32 {
    if !has_reading {
        return 0.0;
    }
    let scale = (chrome_font_size / 14.0).max(1.0);
    if compact {
        let pill = if expanded || has_unseen { 118.0 } else { 96.0 };
        let actions = if has_compact_actions { 88.0 } else { 0.0 };
        (pill + actions) * scale
    } else if expanded {
        let base = 296.0;
        let unseen = if has_unseen { 78.0 } else { 0.0 };
        let review = if has_selection { 64.0 } else { 0.0 };
        (base + unseen + review) * scale
    } else {
        let bookmark = if has_compact_actions { 32.0 } else { 0.0 };
        (148.0 + bookmark) * scale
    }
}

/// Square bordered header/composer control.
pub(crate) fn header_outlined_style(
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    move |theme, status| {
        let hovered = matches!(status, button::Status::Hovered);
        let pressed = matches!(status, button::Status::Pressed);
        let disabled = matches!(status, button::Status::Disabled);
        button::Style {
            background: Some(
                if pressed {
                    rgb(color::ACCENT).scale_alpha(0.22)
                } else {
                    shell::rgba(
                        if hovered {
                            color::ACCENT_PALE
                        } else {
                            color::CONTROL_SURFACE
                        },
                        theme.palette().background.a,
                    )
                }
                .into(),
            ),
            text_color: rgb(if disabled {
                color::DISABLED_TEXT
            } else {
                color::CHROME_TEXT
            }),
            border: iced::Border {
                color: if pressed {
                    rgb(color::ACCENT).scale_alpha(0.8)
                } else if hovered {
                    rgb(color::ACCENT).scale_alpha(0.55)
                } else {
                    rgb(color::CONTROL_BORDER)
                },
                width: 1.0,
                radius: shell::CONTROL_RADIUS.into(),
            },
            ..Default::default()
        }
    }
}

/// Abbreviate the user's home directory in a session title.
fn abbreviate_home(title: &str) -> String {
    let Some(home) = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .and_then(|home| home.to_str().map(str::to_owned))
        .filter(|home| home.len() > 1)
    else {
        return title.to_owned();
    };
    let home = home.trim_end_matches('/');
    let mut out = String::with_capacity(title.len());
    let mut rest = title;
    while let Some(index) = rest.find(home) {
        let after = &rest[index + home.len()..];
        let boundary_before = index == 0 || rest[..index].ends_with([' ', ':', '(']);
        let boundary_after = after.is_empty() || after.starts_with(['/', ' ', ')']);
        out.push_str(&rest[..index]);
        if boundary_before && boundary_after {
            out.push('~');
        } else {
            out.push_str(home);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

pub(crate) fn accent_pill_background() -> iced::Background {
    iced::gradient::Linear::new(iced::Radians::PI)
        .add_stop(0.0, rgb(color::ACCENT).scale_alpha(0.9))
        .add_stop(1.0, rgb(color::ACCENT))
        .into()
}

fn panel(
    theme: &iced::Theme,
    background: [u8; 3],
    border: [u8; 3],
    radius: f32,
) -> container::Style {
    container::Style {
        background: Some(shell::rgba(background, theme.palette().background.a).into()),
        text_color: Some(rgb(color::CHROME_TEXT)),
        border: iced::Border {
            color: shell::rgba(border, theme.palette().background.a),
            width: 1.0,
            radius: radius.into(),
        },
        shadow: iced::Shadow::default(),
        ..Default::default()
    }
}

pub(crate) fn control(
    selected: bool,
    light: bool,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    move |theme, status| {
        let hovered = matches!(status, button::Status::Hovered);
        let pressed = matches!(status, button::Status::Pressed);
        let disabled = matches!(status, button::Status::Disabled);
        button::Style {
            background: (selected || hovered || pressed || light).then(|| {
                if pressed {
                    rgb(color::ACCENT).scale_alpha(if light { 0.24 } else { 0.28 })
                } else {
                    shell::rgba(
                        if selected {
                            if light {
                                color::ACCENT_PALE
                            } else {
                                color::NAVIGATION_SELECTED
                            }
                        } else if hovered {
                            color::ACCENT_PALE
                        } else {
                            color::CONTROL_SURFACE
                        },
                        theme.palette().background.a,
                    )
                }
                .into()
            }),
            text_color: rgb(if disabled {
                if light {
                    color::CANVAS_MUTED
                } else {
                    color::CHROME_MUTED
                }
            } else if light {
                color::CANVAS_TEXT
            } else {
                color::CHROME_TEXT
            }),
            border: iced::Border {
                color: if pressed {
                    rgb(color::ACCENT).scale_alpha(0.75)
                } else if selected && !light {
                    rgb(color::ACCENT).scale_alpha(0.42)
                } else if light && (selected || hovered) {
                    rgb(color::CONTROL_BORDER)
                } else {
                    Color::TRANSPARENT
                },
                width: if pressed || selected || (light && hovered) {
                    1.0
                } else {
                    0.0
                },
                radius: shell::CONTROL_RADIUS.into(),
            },
            ..Default::default()
        }
    }
}

fn mode_control(selected: bool) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |theme, status| {
        let hovered = matches!(status, button::Status::Hovered);
        let pressed = matches!(status, button::Status::Pressed);
        let mut style = control(selected, false)(theme, status);
        style.border = iced::Border {
            color: if pressed {
                rgb(color::ACCENT).scale_alpha(0.8)
            } else if hovered {
                rgb(color::ACCENT).scale_alpha(0.5)
            } else {
                rgb(color::CONTROL_BORDER)
            },
            width: 1.0,
            radius: shell::CONTROL_RADIUS.into(),
        };
        if !selected {
            style.background = Some(
                if pressed {
                    rgb(color::ACCENT).scale_alpha(0.22)
                } else if hovered {
                    shell::rgba(color::ACCENT_PALE, theme.palette().background.a)
                } else {
                    shell::rgba(color::CONTROL_SURFACE, theme.palette().background.a)
                }
                .into(),
            );
        }
        if selected {
            style.background = Some(rgb([69, 105, 207]).into());
            style.border.color = rgb(color::ACCENT).scale_alpha(if pressed { 0.85 } else { 0.55 });
            style.border.width = 1.0;
        }
        style
    }
}

fn label(
    value: impl Into<String>,
    size: f32,
    muted: bool,
    light: bool,
) -> iced::widget::Text<'static> {
    text(value.into())
        .font(iced::Font::with_name(shell::FONT_SANS))
        .size(size)
        .color(rgb(match (muted, light) {
            (true, true) => color::CANVAS_MUTED,
            (false, true) => color::CANVAS_TEXT,
            (true, false) => color::CHROME_MUTED,
            (false, false) => color::CHROME_TEXT,
        }))
}

// Only measure a bounded, public editor title. Use the same font, shaping
// and fallback as the actual Iced text, including for wide CJK glyphs.
pub(crate) fn editor_heading(
    heading: crate::jvide_heading::Heading<'_>,
    prefix: &str,
    width: f32,
    size: f32,
    font: iced::Font,
) -> String {
    use iced::advanced::text::{Paragraph, Renderer, Text, Wrapping};
    heading.compact(|candidate| {
        let with_prefix;
        let content = if prefix.is_empty() {
            candidate
        } else {
            with_prefix = format!("{prefix}{candidate}");
            &with_prefix
        };
        let paragraph = <iced::Renderer as Renderer>::Paragraph::with_text(Text {
            content,
            bounds: iced::Size::INFINITE,
            size: iced::Pixels(size),
            line_height: Default::default(),
            font,
            align_x: Default::default(),
            align_y: iced::alignment::Vertical::Top,
            shaping: Default::default(),
            wrapping: Wrapping::None,
        });
        paragraph.min_width().ceil() <= width
    })
}

pub(crate) fn editor_sidebar_text<'a>(
    label: iced::widget::Text<'a>,
    editor: Option<crate::jvide_heading::Heading<'_>>,
) -> iced::widget::Text<'a> {
    // The selected row is the lightest of the glass navigation surfaces.
    editor_text(label, editor, rgb(color::NAVIGATION_SELECTED))
}

fn editor_text<'a>(
    label: iced::widget::Text<'a>,
    editor: Option<crate::jvide_heading::Heading<'_>>,
    surface: Color,
) -> iced::widget::Text<'a> {
    let Some(emphasis) = editor.and_then(|h| h.emphasis()) else {
        return label;
    };
    label.style(move |theme| text::Style {
        color: Some(editor_ink(emphasis, theme.palette(), surface)),
    })
}

fn editor_ink(
    emphasis: crate::jvide_heading::Emphasis,
    palette: iced::theme::Palette,
    surface: Color,
) -> Color {
    use crate::jvide_heading::Emphasis;
    let ink = match emphasis {
        Emphasis::Unsaved => palette.primary,
        Emphasis::Shell => palette.text,
        Emphasis::Error => palette.danger,
        Emphasis::Warning => palette.warning,
    };
    let color = crate::theme::legible_accent(ink, surface, palette.text);
    if color.relative_contrast(surface) >= 4.5 {
        color
    } else if Color::BLACK.relative_contrast(surface) >= 4.5 {
        Color::BLACK
    } else {
        Color::WHITE
    }
}

fn short(value: &str, count: usize) -> String {
    let mut result: String = value.chars().take(count).collect();
    if value.chars().count() > count {
        result.push('…');
    }
    result
}

fn assistant_state_label(state: jterm_core::agent::AgentState) -> &'static str {
    use jterm_core::agent::AgentState;
    match state {
        AgentState::Ready => "Ready for a task",
        AgentState::AwaitingModel => "Waiting for the model",
        AgentState::AwaitingApproval { .. } => "Command awaiting your approval",
        AgentState::AwaitingObservation { .. } => "Approved command running",
        AgentState::Completed => "Task completed",
        AgentState::Cancelled => "Session cancelled",
        AgentState::TurnLimitReached => "Turn limit reached",
    }
}

/// Private tab titles also suppress details and clipboard actions in Context.
fn context_command(private: bool, command: Option<&str>) -> Option<String> {
    (!private)
        .then_some(command)
        .flatten()
        .filter(|command| !command.trim().is_empty())
        .map(|command| jterm_core::review_input::safe_inline_display(command, 4096))
}

fn context_exit_label(exit: Option<i32>, duration_ms: Option<u64>) -> String {
    let status = match exit {
        Some(0) => "Last command succeeded · exit 0".into(),
        Some(code) => format!("Last command exited with {code}"),
        None => "No recorded command exit".into(),
    };
    match duration_ms {
        Some(duration) => format!("{status} · {:.2}s", duration as f64 / 1000.0),
        None => status,
    }
}

impl Frost {
    fn chrome_label(
        &self,
        value: impl Into<String>,
        size: f32,
        muted: bool,
        light: bool,
    ) -> iced::widget::Text<'static> {
        label(
            value,
            ui_typography::reference_role_size(size, self.chrome_font_size()),
            muted,
            light,
        )
    }
    fn chrome_row_height(&self, roles: f32, minimum: f32, padding: f32) -> f32 {
        if self.chrome_font_size() <= 14.0 {
            minimum
        } else {
            ui_typography::row_height(
                ui_typography::reference_role_size(roles, self.chrome_font_size()),
                minimum,
                padding,
            )
        }
    }
    fn chrome_section(&self, value: &'static str) -> Element<'static, Message> {
        container(self.chrome_label(value, 9.0, true, false))
            .padding([4, 0])
            .into()
    }

    pub(crate) fn reference_navigation_docked(&self, requested: bool) -> bool {
        let alternate = self.codex_ide.is_none()
            && !self.ai_chats.is_open
            && self.agent_sessions.workspace_task.is_none()
            && self.sessions.get(self.active).is_some_and(|session| {
                session.terminal.is_alt_buffer_active() && !self.vim9_tabs.contains_key(&session.id)
            });
        crate::glass_layout::dock_navigation(self.win_size.width, alternate, requested)
    }

    pub(crate) fn reference_layout(&self) -> shell::Layout {
        let mut layout = self.reference_eva_dock().unwrap_or_else(|| {
            shell::Layout::with_panels(
                self.win_size.width,
                self.win_size.height,
                self.config.sidebar_width,
                self.config.inspector_width,
                self.reference_navigation_docked(self.sidebar_open),
                self.reference_inspector_open,
            )
            .with_chrome_font_size(self.chrome_font_size())
        });
        if !self.config.is_card_mode() {
            layout.composer.height = 0.0;
            layout.composer.y = layout.center.bottom();
        }
        layout
    }

    fn reference_eva_dock(&self) -> Option<shell::Layout> {
        if !self.eva_work_card_open() || self.is_split() {
            return None;
        }
        let inspector_width = self
            .config
            .inspector_width
            .filter(|width| width.is_finite())
            .unwrap_or(360.0)
            .clamp(320.0, 420.0);
        let layout = shell::Layout::with_panels(
            self.win_size.width,
            self.win_size.height,
            self.config.sidebar_width,
            Some(inspector_width),
            self.reference_navigation_docked(self.sidebar_open),
            true,
        )
        .with_chrome_font_size(self.chrome_font_size());
        let inspector = layout.inspector?;
        let raw = layout.native_budget(0.0, 0.0, None).raw;
        let (columns, _) = self.metrics.grid_size(
            (raw.width - terminal_view::SCROLLBAR_WIDTH).max(0.0),
            raw.height,
        );
        (inspector.width >= 320.0 && columns >= 80).then_some(layout)
    }

    pub(crate) fn reference_eva_full_width(&self) -> bool {
        self.eva_work_card_open() && self.reference_eva_dock().is_none()
    }

    pub(crate) fn reference_navigation_width(&self) -> f32 {
        self.reference_layout().navigation.map_or_else(
            || {
                self.config
                    .sidebar_width
                    .and_then(crate::glass_layout::sidebar_width)
                    .unwrap_or(crate::glass_shell_tokens::NAVIGATION_WIDTH)
                    .min((self.win_size.width - self.reference_layout().rail.right()).max(0.0))
            },
            |panel| panel.width,
        )
    }

    pub(crate) fn reference_inspector_width(&self) -> f32 {
        self.reference_layout().inspector.map_or_else(
            || {
                self.config
                    .inspector_width
                    .and_then(crate::glass_layout::inspector_width)
                    .unwrap_or(shell::INSPECTOR_WIDTH)
                    .min(
                        (self.win_size.width
                            - crate::glass_shell_tokens::OUTER_LEFT
                            - crate::glass_shell_tokens::OUTER_RIGHT
                            - crate::glass_shell_tokens::INSPECTOR_GAP)
                            .max(0.0),
                    )
            },
            |panel| panel.width,
        )
    }

    fn reference_resize_grip(
        &self,
        side: crate::sidebar_resize::Side,
        width: f32,
    ) -> Element<'_, Message> {
        crate::sidebar_resize::grip(
            width,
            self.sidebar_resize.is_some_and(|drag| drag.side == side),
            self.c_accent(),
            match side {
                crate::sidebar_resize::Side::Navigation => Color::TRANSPARENT,
                crate::sidebar_resize::Side::Inspector => self.c_border(),
            },
            move |action| Message::SidebarResize(side, action),
        )
    }

    pub(crate) fn reference_private_title(&self) -> bool {
        self.tabs
            .get(self.active_tab)
            .is_some_and(|tab| tab.private_title)
    }

    fn reference_session_location(&self) -> Option<&'static str> {
        self.sessions.get(self.active).map(|session| {
            if self.reference_private_title() {
                "Private"
            } else if session.managed_remote {
                "Remote"
            } else {
                "Local"
            }
        })
    }

    fn reference_cwd(&self) -> String {
        if self.reference_private_title() {
            return "Private workspace".into();
        }
        self.sessions
            .get(self.active)
            .and_then(|session| {
                if session.managed_remote {
                    Some("Remote terminal".into())
                } else {
                    session.cwd_display()
                }
            })
            .unwrap_or_else(|| "Local workspace".into())
    }

    pub(crate) fn reference_theme(config: &Config) -> Theme {
        let mut theme = Theme::get_theme(&config.theme).unwrap_or_default();
        // Glass controls have their own chrome. Terminal colors, including
        // the default and light presets, belong to the selected theme.
        theme.ui.window_bg = color::CANVAS;
        theme.ui.panel_bg = color::INSPECTOR_CARD;
        theme.ui.text = color::CHROME_TEXT;
        theme.ui.text_disabled = color::CHROME_MUTED;
        theme.ui.border = color::DARK_BORDER;
        theme.tabbar.bg = color::TITLEBAR;
        theme.tabbar.active_border = color::ACCENT;
        theme
    }

    fn shell_button(
        &self,
        value: impl Into<String>,
        action: Message,
        selected: bool,
        light: bool,
    ) -> iced::widget::Button<'static, Message> {
        button(self.chrome_label(value, 11.0, false, light))
            .on_press(action)
            .height(crate::glass_layout::chrome_control_height(
                self.chrome_font_size(),
            ))
            .padding([4, 8])
            .style(control(selected, light))
    }

    /// Full-width bordered inspector entry with a trailing chevron.
    fn inspector_row(
        &self,
        value: impl Into<String>,
        action: Message,
    ) -> Element<'static, Message> {
        button(
            row![
                self.chrome_label(value, 11.5, false, false)
                    .width(Length::Fill)
                    .wrapping(text::Wrapping::None),
                local_icon(LocalIcon::ChevronRight, rgb(color::CHROME_MUTED), 13.0),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
        )
        .on_press(action)
        .width(Length::Fill)
        .height(crate::glass_layout::chrome_control_height(self.chrome_font_size()) + 8.0)
        .padding([4, 12])
        .style(|theme, status| {
            let hovered = matches!(status, button::Status::Hovered);
            let pressed = matches!(status, button::Status::Pressed);
            button::Style {
                background: Some(
                    if pressed {
                        rgb(color::ACCENT).scale_alpha(0.22)
                    } else {
                        shell::rgba(
                            if hovered {
                                color::ACCENT_PALE
                            } else {
                                color::CONTROL_SURFACE
                            },
                            theme.palette().background.a,
                        )
                    }
                    .into(),
                ),
                text_color: rgb(color::CHROME_TEXT),
                border: iced::Border {
                    color: if pressed {
                        rgb(color::ACCENT).scale_alpha(0.8)
                    } else if hovered {
                        rgb(color::ACCENT).scale_alpha(0.55)
                    } else {
                        rgb(color::CONTROL_BORDER)
                    },
                    width: 1.0,
                    radius: shell::CARD_RADIUS.into(),
                },
                ..Default::default()
            }
        })
        .into()
    }

    fn vector_button(
        &self,
        glyph: Icon,
        action: Message,
        selected: bool,
    ) -> iced::widget::Button<'static, Message> {
        button(container(vector_icon(glyph, rgb(color::CHROME_TEXT), 14.0)).center(32))
            .on_press(action)
            .width(32)
            .height(32)
            .padding(0)
            .style(control(selected, true))
    }

    pub(crate) fn reference_topbar(&self) -> Element<'_, Message> {
        let mode_width = shell::MODE_CONTROL_MIN_WIDTH * (self.chrome_font_size() / 14.0).max(1.0);
        let compact =
            self.win_size.width < 510.0 + 4.0 * mode_width || self.chrome_font_size() > 24.0;
        let window_control = |glyph: &'static str, action: Message, close_btn: bool| {
            let btn = button(container(label(glyph, 16.0, false, false)).center(28))
                .on_press(action)
                .width(28)
                .height(28)
                .padding(0);
            if close_btn {
                btn.style(|_theme, status| {
                    let hovered = matches!(status, button::Status::Hovered);
                    let pressed = matches!(status, button::Status::Pressed);
                    button::Style {
                        background: (hovered || pressed).then(|| {
                            Color::from_rgba8(
                                if pressed { 196 } else { 220 },
                                if pressed { 48 } else { 68 },
                                if pressed { 48 } else { 68 },
                                if pressed { 0.96 } else { 0.85 },
                            )
                            .into()
                        }),
                        text_color: if hovered || pressed {
                            Color::WHITE
                        } else {
                            rgb(color::CHROME_TEXT)
                        },
                        border: iced::Border {
                            radius: shell::CONTROL_RADIUS.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }
                })
            } else {
                btn.style(control(false, false))
            }
        };
        let controls = row![
            window_control("×", Message::WindowClose, true),
            window_control("−", Message::WindowMinimize, false),
            window_control("□", Message::WindowToggleMaximize, false),
        ]
        .spacing(0)
        .width(84.0)
        .align_y(iced::Alignment::Center);
        let identity = row![
            crate::reference_icon::identity("frost", 22.0),
            self.chrome_label(
                if self.win_size.width >= 850.0 && !compact {
                    "Frost"
                } else {
                    ""
                },
                16.0,
                false,
                false,
            )
            .font(iced::Font {
                weight: iced::font::Weight::Bold,
                ..iced::Font::with_name(shell::FONT_SANS)
            }),
        ]
        .spacing(6)
        .align_y(iced::Alignment::Center);
        let search_width = if compact || self.win_size.width < 1020.0 {
            32.0
        } else {
            (self.win_size.width - 880.0).clamp(260.0, shell::SEARCH_WIDTH)
        };
        let search: Element<'_, Message> = if search_width > 32.0 {
            button(
                row![
                    vector_icon(Icon::Search, rgb(color::CHROME_MUTED), 16.0),
                    self.chrome_label(
                        if search_width >= 390.0 && self.chrome_font_size() <= 14.0 {
                            "Search commands, files, sessions…"
                        } else {
                            "Search"
                        },
                        12.0,
                        true,
                        false
                    ),
                    Space::new().width(Length::Fill),
                    container(
                        self.chrome_label("Ctrl+Shift+P", 11.0, true, false)
                            .font(iced::Font::MONOSPACE)
                    )
                    .padding([2, 5])
                    .style(|theme| panel(
                        theme,
                        color::TITLEBAR,
                        color::DARK_BORDER,
                        4.0
                    ))
                ]
                .spacing(6)
                .align_y(iced::Alignment::Center),
            )
            .on_press(Message::ReferencePalette)
            .width(Length::Fixed(search_width))
            .height(crate::glass_layout::chrome_control_height(
                self.chrome_font_size(),
            ))
            .padding([3, 9])
            .style(|theme, status| {
                let hovered = matches!(status, button::Status::Hovered);
                let pressed = matches!(status, button::Status::Pressed);
                let mut style = control(false, false)(theme, status);
                style.background = Some(
                    rgb(if hovered || pressed {
                        color::INSPECTOR_CARD
                    } else {
                        [14, 22, 37]
                    })
                    .into(),
                );
                style.border = iced::Border {
                    color: if pressed {
                        rgb(color::ACCENT).scale_alpha(0.75)
                    } else if hovered {
                        rgb(color::ACCENT).scale_alpha(0.45)
                    } else {
                        rgb(color::DARK_BORDER)
                    },
                    width: 1.0,
                    radius: shell::CONTROL_RADIUS.into(),
                };
                style
            })
            .into()
        } else {
            self.vector_button(Icon::Search, Message::ReferencePalette, false)
                .into()
        };
        let mode = self.config.effective_terminal_mode();
        let search_x = (self.win_size.width - search_width) * 0.5 + shell::SEARCH_CENTER_OFFSET;
        let right_minimum = (if compact {
            90.0
        } else {
            mode_width * 4.0 + 18.0
        }) + 32.0
            + if self.eva.is_some() { 48.0 } else { 0.0 }
            + if self.win_size.width >= 500.0 {
                28.0 + 4.0 * shell::METADATA_GAP
            } else {
                3.0 * shell::METADATA_GAP
            };
        let left_width = (search_x - 14.0)
            .max(106.0)
            .min((self.win_size.width - search_width - right_minimum - 28.0).max(106.0));
        let identity: Element<'_, Message> = if self.win_size.width >= 560.0 {
            identity.into()
        } else {
            Space::new().into()
        };
        let left = row![controls, identity]
            .spacing(6)
            .align_y(iced::Alignment::Center)
            .width(left_width);
        let mode_popup = crate::theme::popup_style(&self.theme);
        let mode_button = |caption, mode: config::TerminalMode, selected| {
            let tip_text = match mode {
                config::TerminalMode::Shell => {
                    "Shell — classic raw terminal stream without block overlays"
                }
                config::TerminalMode::Block | config::TerminalMode::Normal => {
                    "Block — boxed command cards with a docked prompt composer"
                }
                config::TerminalMode::Unified => {
                    "Unified — continuous full-bleed terminal with subtle semantic rails, pill badges, and block navigation"
                }
                config::TerminalMode::Chat => {
                    "Chat — conversation transcript with a docked live shell"
                }
            };
            tooltip(
                button(
                    container(self.chrome_label(caption, 12.0, false, false))
                        .center_x(Length::Fill),
                )
                .on_press(Message::SetTerminalMode(mode))
                .width(mode_width)
                .height(crate::glass_layout::chrome_control_height(
                    self.chrome_font_size(),
                ))
                .padding([4, 8])
                .style(mode_control(selected)),
                self.chrome_label(tip_text, 10.0, false, true),
                iced::widget::tooltip::Position::Bottom,
            )
            .delay(std::time::Duration::from_millis(400))
            .gap(4)
            .padding(6)
            .style(move |_| mode_popup)
        };
        let mut right = row![Space::new().width(Length::Fill)]
            .spacing(6)
            .align_y(iced::Alignment::Center)
            .width(Length::Fill);
        if !compact {
            for choice in config::TerminalMode::PRESENTATIONS {
                right = right.push(mode_button(choice.label(), choice, mode == choice));
            }
        } else {
            right = right.push(
                iced::widget::pick_list(
                    config::TerminalMode::PRESENTATIONS,
                    Some(mode),
                    Message::SetTerminalMode,
                )
                .text_size(self.chrome_font_size().clamp(11.0, 15.0))
                .padding([4, 6])
                .style(self.popup_picker_style())
                .menu_style(self.popup_menu_style()),
            );
        }
        if self.win_size.width >= 500.0 {
            right =
                right.push(self.vector_button(Icon::Settings, Message::ToggleConfigPanel, false));
        }
        if self.eva.is_some() {
            right = right.push(
                self.eva_trace_widget(
                    button(self.chrome_label("Eva", 11.0, false, false))
                        .on_press(Message::Eva(crate::eva_companion::Event::ToggleDetails))
                        .height(crate::glass_layout::chrome_control_height(
                            self.chrome_font_size(),
                        ))
                        .padding([4, 8])
                        .style(control(self.eva_work_card_open(), false)),
                    crate::eva_native_trace::Metric::Click,
                    u64::from(self.eva_work_card_open()),
                ),
            );
        }
        let inspector_visible = self.reference_inspector_visible();
        right = right.push(tooltip(
            self.vector_button(
                Icon::PanelRight,
                Message::ReferenceInspectorToggle,
                inspector_visible,
            ),
            self.chrome_label(
                if inspector_visible {
                    "Hide right sidebar"
                } else {
                    "Show right sidebar"
                },
                10.0,
                false,
                false,
            ),
            tooltip::Position::Bottom,
        ));
        let bar = row![left, search, right]
            .spacing(6)
            .align_y(iced::Alignment::Center)
            .width(Length::Fill);
        container(
            mouse_area(bar)
                .on_press(Message::WindowDrag)
                .on_double_click(Message::WindowToggleMaximize),
        )
        .padding([0, 8])
        .height(self.reference_layout().titlebar.height)
        .align_y(iced::Alignment::Center)
        .style(|theme| {
            panel(
                theme,
                color::TITLEBAR,
                color::DARK_BORDER,
                shell::CARD_RADIUS,
            )
        })
        .into()
    }

    fn reference_rail(&self) -> Element<'_, Message> {
        let entry = |glyph: Icon,
                     hint: &'static str,
                     action: Message,
                     selected: bool|
         -> Element<'_, Message> {
            tooltip(
                button(container(vector_icon(glyph, rgb(color::CHROME_TEXT), 14.0)).center(32))
                    .on_press(action)
                    .width(32)
                    .height(32)
                    .padding(0)
                    .style(control(selected, false)),
                self.chrome_label(hint, 11.0, false, false),
                tooltip::Position::Right,
            )
            .into()
        };
        let mut rail = column![].spacing(6).align_x(iced::Alignment::Center);
        for (key, title) in jterm_core::reference_conversation::RAIL_NAVIGATION {
            let (action, selected) = match key {
                "workspace" => (
                    Message::ReferenceNavigationToggle,
                    self.reference_layout().navigation.is_some()
                        || self.reference_navigation_drawer_visible(),
                ),
                "folder" => (
                    Message::ReferenceInspector(InspectorTab::Files),
                    self.reference_inspector_tab == InspectorTab::Files,
                ),
                "terminal" => (Message::ReferenceFocusTerminal, false),
                "agent" => (Message::TaskPanelToggle, self.tasks_surface_visible()),
                "search" => (
                    Message::ReferenceCommand(keybindings::Command::SearchOpen),
                    false,
                ),
                _ => unreachable!("shared rail key"),
            };
            let title = if key == "workspace" {
                if self.reference_layout().navigation.is_some()
                    || self.reference_navigation_drawer_visible()
                {
                    "Hide left sidebar"
                } else {
                    "Show left sidebar"
                }
            } else {
                title
            };
            rail = rail.push(entry(Icon::from_key(key), title, action, selected));
            if key == "search" {
                rail = rail.push(entry(
                    Icon::Conversation,
                    "Codex IDE",
                    Message::Codex(crate::codex_workspace::Action::Open),
                    self.codex_ide.is_some(),
                ));
            }
        }
        let initial = std::env::var("USER")
            .unwrap_or_else(|_| "User".into())
            .chars()
            .next()
            .unwrap_or('U')
            .to_uppercase()
            .collect::<String>();
        container(
            rail.push(Space::new().height(Length::Fill))
                .push(entry(
                    Icon::Settings,
                    "Settings",
                    Message::ToggleConfigPanel,
                    self.config_panel_open,
                ))
                .push(
                    container(label(initial, 14.0, false, false).center())
                        .width(shell::PROFILE_DIAMETER)
                        .height(shell::PROFILE_DIAMETER)
                        .center(shell::PROFILE_DIAMETER)
                        .style(|theme| {
                            panel(
                                theme,
                                color::PROFILE_BACKGROUND,
                                color::PROFILE_BORDER,
                                shell::PROFILE_DIAMETER / 2.0,
                            )
                        }),
                ),
        )
        .padding(iced::Padding {
            top: 6.0,
            right: 0.0,
            bottom: 6.0,
            left: 0.0,
        })
        .width(self.reference_layout().rail.width)
        .align_x(iced::Alignment::Center)
        .height(Length::Fill)
        .style(|theme| panel(theme, color::RAIL, color::DARK_BORDER, shell::CARD_RADIUS))
        .into()
    }

    fn reference_navigation(&self) -> Element<'_, Message> {
        if !jterm_core::reference_conversation::fixture_enabled() {
            return self.workspace_navigation();
        }
        use jterm_core::reference_conversation as model;
        let fixture = model::fixture_enabled();
        let cwd = self.reference_cwd();
        let workspace = std::path::Path::new(&cwd)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&cwd);
        let actual_branch = self
            .sessions
            .get(self.active)
            .filter(|session| !self.reference_private_title() && !session.managed_remote)
            .and_then(|session| session.git_meta_cache.as_ref())
            .map(|meta| meta.branch.as_str());
        let branch_metadata = if fixture {
            model::acceptance_fixture()
                .inspector
                .metadata
                .into_iter()
                .find(|(key, _)| key == "Branch")
                .map(|(_, value)| value)
                .unwrap_or_else(|| "main · sample".into())
        } else {
            actual_branch.unwrap_or("Local").to_owned()
        };
        let branch = if fixture {
            branch_metadata.split_whitespace().next().unwrap_or("main")
        } else {
            &branch_metadata
        };
        let branch_slot: Element<'_, Message> = if fixture || actual_branch.is_some() {
            row![
                vector_icon(Icon::Branch, rgb(color::CHROME_MUTED), 10.0),
                self.chrome_label(short(branch, 6), 8.0, true, false)
                    .wrapping(text::Wrapping::None)
            ]
            .spacing(3)
            .align_y(iced::Alignment::Center)
            .into()
        } else {
            self.chrome_label("Local", 8.0, true, false).into()
        };
        let selector = tooltip(
            button(
                row![
                    vector_icon(Icon::Files, rgb(color::CHROME_MUTED), 14.0),
                    container(
                        self.chrome_label(
                            short(
                                if fixture {
                                    "Canvas workspace"
                                } else {
                                    workspace
                                },
                                12
                            ),
                            11.0,
                            false,
                            false
                        )
                        .width(Length::Fill)
                        .wrapping(text::Wrapping::None)
                    )
                    .width(Length::Fill)
                    .clip(true),
                    container(branch_slot).width(49).clip(true),
                    vector_icon(Icon::ChevronDown, rgb(color::CHROME_MUTED), 13.0)
                ]
                .spacing(7)
                .align_y(iced::Alignment::Center),
            )
            .on_press(Message::ReferenceWorkspaceToggle)
            .height(crate::glass_layout::chrome_control_height(
                self.chrome_font_size(),
            ))
            .padding([4, 6])
            .style(control(false, false)),
            self.chrome_label(
                format!("Switch workspace tab · {cwd} · {branch_metadata}"),
                10.0,
                false,
                false,
            ),
            tooltip::Position::Right,
        );
        let mut destinations = column![].spacing(shell::NAVIGATION_ROW_GAP);
        for (index, (key, title)) in model::NAVIGATION.iter().enumerate() {
            let action = match *key {
                "conversation" | "terminal" => Message::ReferenceFocusTerminal,
                "folder" => Message::ReferenceInspector(InspectorTab::Files),
                "agent" => {
                    if self.config.experimental_task_sidebar {
                        Message::TaskPanelToggle
                    } else {
                        Message::ReferenceCommand(keybindings::Command::AgentToggle)
                    }
                }
                _ => Message::ToggleConfigPanel,
            };
            let title = if *key == "conversation" {
                self.config.effective_terminal_mode().label()
            } else {
                title
            };
            destinations = destinations.push(tooltip(
                button(
                    row![
                        vector_icon(Icon::from_key(key), rgb(color::CHROME_MUTED), 13.0),
                        container(
                            self.chrome_label(title, 10.0, false, false)
                                .width(Length::Fill)
                                .wrapping(text::Wrapping::None)
                        )
                        .width(Length::Fill)
                        .clip(true)
                    ]
                    .spacing(8)
                    .align_y(iced::Alignment::Center),
                )
                .on_press(action)
                .height(self.chrome_row_height(10.0, shell::NAVIGATION_ROW_HEIGHT, 10.0))
                .width(Length::Fill)
                .padding([5, 8])
                .style(control(index == 0, false)),
                self.chrome_label(title, 10.0, false, false),
                tooltip::Position::Right,
            ));
        }
        let mut recent = column![].spacing(3);
        if fixture {
            for item in model::fixture_recent_entries() {
                recent = recent.push(
                    container(
                        row![
                            vector_icon(
                                Icon::from_key(item.icon_key),
                                rgb(color::CHROME_MUTED),
                                13.0
                            ),
                            column![
                                tooltip(
                                    container(
                                        self.chrome_label(&item.title, 10.0, false, false)
                                            .wrapping(text::Wrapping::None)
                                    )
                                    .width(Length::Fill)
                                    .clip(true),
                                    self.chrome_label(item.title, 10.0, false, false),
                                    tooltip::Position::Right
                                ),
                                self.chrome_label(item.detail, 8.0, true, false)
                                    .wrapping(text::Wrapping::None)
                            ]
                            .spacing(1)
                            .width(Length::Fill),
                            self.chrome_label(item.time, 8.0, true, false)
                        ]
                        .spacing(7)
                        .align_y(iced::Alignment::Center),
                    )
                    .height(self.chrome_row_height(18.0, shell::RECENT_ROW_HEIGHT.max(43.0), 7.0))
                    .width(Length::Fill)
                    .clip(true)
                    .padding([3, 7])
                    .style(move |theme| {
                        panel(
                            theme,
                            if item.selected {
                                color::NAVIGATION_SELECTED
                            } else {
                                color::NAVIGATION
                            },
                            color::NAVIGATION,
                            6.0,
                        )
                    }),
                );
            }
        } else {
            for (index, tab) in self.tabs.iter().enumerate() {
                let active = index == self.active_tab;
                let title = self.tab_label(index);
                let editor = crate::jvide_heading::Heading::new(
                    &title,
                    tab.title.is_none() && !tab.private_title,
                );
                let caption = editor.map(|h| {
                    // Row padding, terminal icon and gap.
                    let width = self.reference_navigation_width()
                        - 2.0 * shell::NAVIGATION_PADDING
                        - 16.0
                        - 14.0
                        - 7.0;
                    editor_heading(
                        h,
                        "",
                        width,
                        ui_typography::reference_role_size(10.0, self.chrome_font_size()),
                        iced::Font::with_name(shell::FONT_SANS),
                    )
                });
                let item = container(
                    row![
                        vector_icon(Icon::Terminal, rgb(color::CHROME_MUTED), 14.0),
                        container(
                            editor_sidebar_text(
                                self.chrome_label(
                                    caption.as_deref().unwrap_or(&title),
                                    10.0,
                                    false,
                                    false
                                ),
                                editor
                            )
                            .width(Length::Fill)
                            .wrapping(text::Wrapping::None)
                        )
                        .width(Length::Fill)
                        .clip(true)
                    ]
                    .spacing(7),
                )
                .height(self.chrome_row_height(10.0, shell::RECENT_ROW_HEIGHT, 14.0))
                .width(Length::Fill)
                .clip(true)
                .padding([7, 8])
                .style(move |theme| {
                    panel(
                        theme,
                        if active {
                            color::NAVIGATION_SELECTED
                        } else {
                            color::NAVIGATION
                        },
                        color::NAVIGATION,
                        7.0,
                    )
                });
                recent = recent.push(tooltip(
                    mouse_area(item)
                        .on_press(Message::TabDragStart(tab.id))
                        .on_release(Message::TabDragEnd(tab.id))
                        .on_right_press(Message::TabMenuOpen(tab.id, iced::Point::ORIGIN)),
                    self.chrome_label(
                        editor.map_or(title.clone(), |h| h.tooltip()),
                        11.0,
                        false,
                        false,
                    ),
                    tooltip::Position::Right,
                ));
            }
        }
        let mut spaces = column![].spacing(3);
        for (name, description) in model::SPACES.iter() {
            let selected = *name == "Frost";
            let description = if fixture || selected {
                *description
            } else {
                "Unavailable here"
            };
            let labels = column![
                self.chrome_label(*name, 10.0, false, false)
                    .width(Length::Fill)
                    .wrapping(text::Wrapping::None),
                self.chrome_label(description, 8.0, true, false)
                    .width(Length::Fill)
                    .wrapping(text::Wrapping::None)
            ]
            .spacing(3)
            .width(Length::Fill);
            spaces = spaces.push(tooltip(
                container(
                    row![
                        crate::reference_icon::identity(name, 22.0),
                        container(labels).width(Length::Fill).clip(true),
                    ]
                    .spacing(9)
                    .align_y(iced::Alignment::Center),
                )
                .height(self.chrome_row_height(18.0, shell::SPACES_ROW_HEIGHT, 7.0))
                .width(Length::Fill)
                .clip(true)
                .padding([2, 6]),
                self.chrome_label(format!("{name} · {description}"), 10.0, false, false),
                tooltip::Position::Right,
            ));
        }
        let navigation = column![
            Space::new().height(shell::NAVIGATION_LABEL_TOP - shell::TITLEBAR_HEIGHT),
            container(self.chrome_label("WORKSPACE", 9.0, true, false)).height(
                self.chrome_row_height(
                    9.0,
                    shell::WORKSPACE_SELECTOR_TOP - shell::NAVIGATION_LABEL_TOP,
                    2.0
                )
            ),
            selector,
            Space::new().height(
                shell::NAVIGATION_ITEMS_TOP
                    - shell::WORKSPACE_SELECTOR_TOP
                    - shell::WORKSPACE_SELECTOR_HEIGHT
            ),
            destinations,
            Space::new().height(8),
            self.chrome_section("RECENT"),
            recent
        ];
        let status = self
            .sessions
            .get(self.active)
            .map(|session| {
                if session.transcript_read_only() {
                    "Session exited"
                } else if session.terminal.is_command_running() {
                    "Command running"
                } else {
                    "Local shell"
                }
            })
            .unwrap_or("No session");
        let footer: Element<'_, Message> = if self.chrome_font_size() <= 24.0 {
            tooltip(
                container(
                    column![
                        container(Space::new().height(1))
                            .width(Length::Fill)
                            .style(|_| container::Style {
                                background: Some(rgb(color::DARK_BORDER).into()),
                                ..Default::default()
                            }),
                        Space::new().height(shell::NAVIGATION_PADDING - 1.0),
                        row![
                            container(Space::new())
                                .width(5)
                                .height(5)
                                .style(|theme| panel(
                                    theme,
                                    color::CHROME_MUTED,
                                    color::CHROME_MUTED,
                                    3.0
                                )),
                            container(
                                self.chrome_label("Local session", 10.0, false, false)
                                    .width(Length::Fill)
                                    .wrapping(text::Wrapping::None)
                            )
                            .width(Length::Fill)
                            .clip(true)
                        ]
                        .spacing(7)
                        .align_y(iced::Alignment::Center),
                        self.chrome_label(status, 8.0, true, false)
                            .width(Length::Fill)
                            .wrapping(text::Wrapping::None)
                    ]
                    .spacing(0),
                )
                .height(
                    (ui_typography::reference_role_size(20.0, self.chrome_font_size()) * 1.3
                        + shell::NAVIGATION_PADDING)
                        .ceil()
                        .max(shell::NAVIGATION_STATUS_HEIGHT),
                )
                .width(Length::Fill)
                .clip(true),
                self.chrome_label(format!("Local session · {status}"), 10.0, false, false),
                tooltip::Position::Right,
            )
            .into()
        } else {
            // The terminal and navigation already expose this session; omit
            // the duplicate status when large text would consume the sidebar.
            Space::new().height(0).into()
        };
        let destinations = column![self.chrome_section("SPACES"), spaces].spacing(3);
        container(column![
            scrollable(navigation).height(Length::Fill),
            self.eva_navigation_avatar(),
            destinations,
            footer,
        ])
        .padding([0.0, shell::NAVIGATION_PADDING])
        .width(self.reference_navigation_width())
        .height(Length::Fill)
        .style(|theme| {
            panel(
                theme,
                color::NAVIGATION,
                color::DARK_BORDER,
                shell::CARD_RADIUS,
            )
        })
        .into()
    }

    fn reference_header(&self) -> Element<'_, Message> {
        let layout = self.reference_layout();
        if self.ai_chats.is_open || self.agent_sessions.workspace_task.is_some() {
            let (title, subtitle) = if self.ai_chats.is_open {
                (
                    self.ai_chats.store.active_title().to_owned(),
                    "API conversation".to_owned(),
                )
            } else {
                self.agent_sessions
                    .workspace_task
                    .and_then(|id| self.task_manager.get(id))
                    .map(|task| {
                        (
                            task.title.clone(),
                            format!("{} · {}", task.provider.display_name(), task.status.label()),
                        )
                    })
                    .unwrap_or_else(|| ("Agent task".into(), String::new()))
            };
            return container(
                row![
                    tooltip(
                        container(
                            column![
                                self.chrome_label(title.clone(), 14.0, false, true)
                                    .width(Length::Fill)
                                    .wrapping(text::Wrapping::None),
                                self.chrome_label(subtitle, 10.0, true, false)
                                    .width(Length::Fill)
                                    .wrapping(text::Wrapping::None)
                            ]
                            .spacing(3)
                            .width(Length::Fill),
                        )
                        .width(Length::Fill)
                        .clip(true),
                        self.chrome_label(title, 10.0, false, true),
                        tooltip::Position::Bottom,
                    )
                    .style(self.popup_style()),
                    button(self.chrome_label("New", 10.0, false, false)).on_press(
                        if self.ai_chats.is_open {
                            Message::AiChatsNewChat
                        } else {
                            Message::TaskComposerOpen
                        }
                    ),
                    button(self.chrome_label("Context", 10.0, false, false))
                        .on_press(Message::ReferenceInspector(InspectorTab::Context))
                ]
                .align_y(iced::Alignment::Center)
                .spacing(8),
            )
            .padding([8, 18])
            .height(layout.header.height)
            .width(Length::Fill)
            .into();
        }
        let name = if jterm_core::reference_conversation::fixture_enabled() {
            jterm_core::reference_conversation::acceptance_fixture().title
        } else {
            abbreviate_home(&self.tab_label(self.active_tab))
        };
        let full_title = if name.starts_with("Workspace / ") {
            name.clone()
        } else {
            format!("Workspace / {name}")
        };
        let tile_size = (layout.header.height - 13.0).clamp(26.0, 36.0);
        let action_size = (tile_size - 4.0).clamp(24.0, 30.0);
        let reading = self
            .config
            .supports_command_navigation()
            .then(|| self.block_reading_header())
            .flatten()
            .or_else(|| self.chat_reading_context_header());
        let (reading_expanded, reading_unseen, reading_has_selection, reading_has_actions) = self
            .sessions
            .get(self.active)
            .map_or((false, false, false, false), |sess| {
                let expanded = if sess.transcript_canvas.enabled() {
                    !sess.transcript_canvas.following()
                } else {
                    sess.projection.scroll_offset() > 0
                } || !sess.block_selection.is_empty();
                let unseen = sess
                    .block_reading
                    .unseen(sess.terminal.command_zones.iter().map(|z| z.id))
                    > 0;
                let has_selection = !sess.block_selection.is_empty();
                let has_actions =
                    expanded || !sess.terminal.command_zones.is_empty() || has_selection;
                (expanded, unseen, has_selection, has_actions)
            });
        let reading_width = block_reading_header_reserved_width(
            reading.is_some(),
            self.block_reading_bar_compact(),
            reading_expanded,
            reading_unseen,
            reading_has_selection,
            reading_has_actions,
            self.chrome_font_size(),
        );
        let show_tile = layout.header.width >= 460.0;
        // A single session title shares the row with its status and actions.
        // Truncate only the visible label; the complete title stays in a tooltip.
        let available = (layout.header.width
            - 2.0 * shell::COMPOSER_INSET
            - if show_tile { tile_size + 12.0 } else { 0.0 }
            - reading_width
            - 3.0 * (action_size + 6.0))
            .max(0.0);
        let title_size = ui_typography::reference_role_size(14.0, self.chrome_font_size());
        let title_chars = (available / (title_size * 0.58).max(1.0)).floor() as usize;
        let font = iced::Font {
            weight: iced::font::Weight::Semibold,
            ..iced::Font::with_name(shell::FONT_SANS)
        };
        // The 4px spacer takes a slot in the header row. Allow for the
        // extra gap before it and for the optional reading controls.
        let title_width = available
            - 4.0
            - if show_tile { 0.0 } else { 6.0 }
            - if reading.is_some() { 6.0 } else { 0.0 };
        let editor = crate::jvide_heading::Heading::new(
            &name,
            self.tabs
                .get(self.active_tab)
                .is_some_and(|t| t.title.is_none() && !t.private_title),
        );
        let heading = self
            .chrome_label(
                editor
                    .map(|h| editor_heading(h, "", title_width, title_size, font))
                    .unwrap_or_else(|| {
                        short(
                            if layout.header.width < 600.0 {
                                &name
                            } else {
                                &full_title
                            },
                            title_chars.saturating_sub(1),
                        )
                    }),
                14.0,
                false,
                true,
            )
            .width(Length::Fill)
            .wrapping(text::Wrapping::None)
            .font(font);
        let heading = editor_text(heading, editor, rgb(color::CANVAS));
        let presentation = self.config.effective_terminal_mode().label();
        let subtitle = self.reference_session_location().map_or_else(
            || format!("{presentation} terminal"),
            |location| format!("{presentation} session • {location}"),
        );
        let heading = tooltip(
            container(column![heading, self.chrome_label(subtitle, 11.0, true, false)].spacing(2))
                .width(Length::Fill)
                .clip(true),
            self.chrome_label(
                format!(
                    "{}\n{}",
                    editor.map_or(full_title, |h| format!("Workspace / {}", h.tooltip())),
                    self.reference_cwd()
                ),
                11.0,
                false,
                true,
            ),
            iced::widget::tooltip::Position::Bottom,
        )
        .style(self.popup_style());
        let tile = container(vector_icon(
            Icon::Terminal,
            rgb(color::ACCENT),
            (tile_size * 0.5).round(),
        ))
        .center(tile_size)
        .style(|_| container::Style {
            background: Some(rgb(color::ACCENT).scale_alpha(0.14).into()),
            border: iced::Border {
                color: rgb(color::ACCENT).scale_alpha(0.45),
                width: 1.0,
                radius: shell::CARD_RADIUS.into(),
            },
            ..Default::default()
        });
        let popup = crate::theme::popup_style(&self.theme);
        let tip = |help: &'static str| self.chrome_label(help, 10.0, false, true);
        let action =
            move |icon, message, help: iced::widget::Text<'static>| -> Element<'static, Message> {
                tooltip(
                    button(
                        container(vector_icon(icon, rgb(color::CHROME_TEXT), 15.0))
                            .center(action_size),
                    )
                    .on_press(message)
                    .width(action_size)
                    .height(action_size)
                    .padding(0)
                    .style(header_outlined_style()),
                    help,
                    iced::widget::tooltip::Position::Bottom,
                )
                .style(move |_| popup)
                .into()
            };
        let mut header = if show_tile {
            row![tile, heading]
        } else {
            row![heading]
        }
        .align_y(iced::Alignment::Center);
        if let Some(reading) = reading {
            header = header.push(reading);
        }
        header = header
            .push(Space::new().width(4))
            .push(action(
                Icon::Plus,
                Message::NewSession,
                tip("New session (Ctrl+Shift+T)"),
            ))
            .push(action(
                Icon::Search,
                Message::ReferenceCommand(keybindings::Command::SearchOpen),
                tip("Find in terminal (Ctrl+Shift+F)"),
            ))
            .push(action(
                Icon::More,
                Message::ReferencePalette,
                tip("Command palette (Ctrl+Shift+P)"),
            ));
        container(header.spacing(6))
            .height(layout.header.height)
            .padding([2.0, shell::COMPOSER_INSET])
            .align_y(iced::Alignment::Center)
            .into()
    }

    pub(crate) fn reference_tools_height(&self) -> f32 {
        self.reference_layout().composer.height
    }

    fn reference_tools(&self) -> Element<'_, Message> {
        let font_scale = (self.chrome_font_size() / 14.0).max(1.0);
        let control_height = crate::glass_layout::chrome_control_height(self.chrome_font_size());
        // Use the rendered composer's inner surface, including sidebar toggles,
        // rather than the original layout's cached composer rectangle.
        let composer_width = self.reference_layout().composer.width;
        let label_size = 11.0;
        let terminal_width = 84.0 * font_scale;
        let tools_width = 82.0 * font_scale;
        // Icon-only actions contain fixed-size vectors, so their width does
        // not need to grow with text zoom. Preserve their full clickable
        // height while leaving room for the input on narrow windows.
        let square = 30.0;
        let gap = shell::METADATA_GAP + 2.0;
        let trailing = 3.0 * square + 8.0 + 2.0 * gap;
        let fixed = shell::COMPOSER_CONTROL_LEFT
            + shell::COMPOSER_CONTROL_RIGHT
            + trailing
            + shell::METADATA_GAP;
        let show_terminal = composer_width >= fixed + terminal_width + gap + square;
        let caption = |title: &'static str, fg: [u8; 3]| {
            self.chrome_label(title, label_size, false, true)
                .color(rgb(fg))
                .wrapping(text::Wrapping::None)
        };
        let mut tools = row![]
            .spacing(shell::METADATA_GAP + 2.0)
            .align_y(iced::Alignment::Center);
        if show_terminal {
            tools = tools.push(
                button(
                    row![
                        vector_icon(Icon::Terminal, rgb(color::CHROME_TEXT), 13.0),
                        caption(
                            jterm_core::reference_conversation::COMPOSER_TOOL_NAMES[3],
                            color::CHROME_TEXT
                        )
                    ]
                    .spacing(6)
                    .align_y(iced::Alignment::Center),
                )
                .on_press(Message::ReferenceFocusTerminal)
                .height(control_height)
                .width(terminal_width)
                .padding([4.0, 10.0])
                .style(move |theme, status| {
                    let mut style = control(false, true)(theme, status);
                    style.background = Some(accent_pill_background());
                    style.text_color = rgb(color::CHROME_TEXT);
                    style.border = iced::Border {
                        color: rgb(color::ACCENT).scale_alpha(
                            if matches!(status, button::Status::Hovered | button::Status::Pressed) {
                                0.9
                            } else {
                                0.5
                            },
                        ),
                        width: 1.0,
                        radius: shell::CONTROL_RADIUS.into(),
                    };
                    style
                }),
            );
        }
        let tools_title = jterm_core::reference_conversation::COMPOSER_TOOL_NAMES[4];
        let tools_icon_only = composer_width
            < fixed
                + tools_width
                + if show_terminal {
                    terminal_width + gap
                } else {
                    0.0
                };
        let mut tools_contents = row![local_icon(
            LocalIcon::Sliders,
            rgb(color::CANVAS_MUTED),
            13.0
        )]
        .spacing(6)
        .align_y(iced::Alignment::Center);
        if !tools_icon_only {
            tools_contents = tools_contents
                .push(caption(tools_title, color::CHROME_TEXT))
                .push(vector_icon(
                    Icon::ChevronDown,
                    rgb(color::CANVAS_MUTED),
                    12.0,
                ));
        }
        let tools_button = button(tools_contents)
            .on_press(Message::ReferenceToolsToggle)
            .height(control_height)
            .width(if tools_icon_only { square } else { tools_width })
            .padding([4.0, 10.0])
            .style(header_outlined_style());
        tools = tools.push(if tools_icon_only {
            Element::from(tooltip(
                tools_button,
                self.chrome_label(tools_title, 10.0, false, true),
                tooltip::Position::Top,
            ))
        } else {
            tools_button.into()
        });
        let popup = crate::theme::popup_style(&self.theme);
        let square_action = |icon: Element<'static, Message>,
                             message: Message,
                             help: &'static str|
         -> Element<'static, Message> {
            tooltip(
                button(container(icon).center(square))
                    .on_press(message)
                    .width(square)
                    .height(control_height)
                    .padding(0)
                    .style(header_outlined_style()),
                text(help).size(10.0),
                tooltip::Position::Top,
            )
            .style(move |_| popup)
            .into()
        };
        let (assistant_message, assistant_help) =
            if self.config.ai_enabled || self.agent.session.is_some() || self.agent.is_open {
                (
                    Message::ReferenceCommand(keybindings::Command::AgentToggle),
                    "Ask the AI assistant",
                )
            } else {
                (
                    Message::ReferenceCommand(keybindings::Command::ConfigOpen),
                    "Configure the AI assistant",
                )
            };
        let mut controls = row![
            square_action(
                vector_icon(Icon::Attach, rgb(color::CHROME_TEXT), 14.0),
                Message::ReferenceInspector(InspectorTab::Files),
                "Insert a file path from Files",
            ),
            square_action(
                local_icon(LocalIcon::Sparkle, rgb(color::CHROME_TEXT), 14.0),
                assistant_message,
                assistant_help,
            ),
        ]
        .spacing(shell::METADATA_GAP + 2.0)
        .align_y(iced::Alignment::Center);
        let action = self.sessions.get(self.active).and_then(|session| {
            let kind = if session.terminal.is_command_running() {
                chat_mode::ControlKind::Interrupt
            } else {
                chat_mode::ControlKind::Submit
            };
            session
                .enabled_chat_control(kind, self.chat_input_ready(session.id))
                .map(|token| match kind {
                    chat_mode::ControlKind::Submit => Message::ChatSubmit(token),
                    chat_mode::ControlKind::Interrupt => Message::ChatInterrupt(token),
                })
        });
        let enabled = action.is_some();
        let running = self
            .sessions
            .get(self.active)
            .is_some_and(|session| session.terminal.is_command_running());
        let send_width = square + 8.0;
        let arrow = container(vector_icon(
            if running { Icon::Close } else { Icon::Send },
            rgb(color::CHROME_TEXT),
            15.0,
        ))
        .center(send_width)
        .width(send_width)
        .height(control_height)
        .style(move |theme| {
            let mut style = panel(
                theme,
                if enabled {
                    color::ACCENT
                } else {
                    color::LIGHT_BORDER
                },
                color::LIGHT_BORDER,
                shell::CONTROL_RADIUS + 2.0,
            );
            if enabled {
                style.background = Some(accent_pill_background());
                style.border.color = rgb(color::ACCENT).scale_alpha(0.7);
            }
            style
        });
        controls = controls.push(tooltip(
            chat_mode::press_control(arrow, action),
            self.chrome_label(
                if !enabled {
                    "Use the terminal keyboard"
                } else if running {
                    "Stop command"
                } else {
                    "Send input"
                },
                10.0,
                false,
                true,
            ),
            tooltip::Position::Top,
        ));
        let tools = row![tools.width(Length::Fill), controls]
            .spacing(shell::METADATA_GAP)
            .align_y(iced::Alignment::Center);
        let tools: Element<'_, Message> = container(tools)
            .padding(iced::Padding {
                top: shell::COMPOSER_CONTROL_BOTTOM,
                right: shell::COMPOSER_CONTROL_RIGHT,
                bottom: shell::COMPOSER_CONTROL_BOTTOM,
                left: shell::COMPOSER_CONTROL_LEFT,
            })
            .height(self.reference_tools_height())
            .align_y(iced::Alignment::Center)
            .into();
        let tools = self.font_zoom_region(font_zoom::Group::Chrome, tools);
        let content: Element<'_, Message> = tools;
        container(content)
            .height(self.reference_tools_height())
            .style(move |theme| {
                let mut style = panel(
                    theme,
                    color::COMPOSER,
                    color::LIGHT_BORDER,
                    shell::COMPOSER_RADIUS,
                );
                style.border.width = 0.0;
                // A docked prompt sits directly above: one continuous card.
                if self.config.is_chat_mode() || self.reference_input_metrics().is_some() {
                    style.border.radius = iced::border::Radius {
                        top_left: 0.0,
                        top_right: 0.0,
                        bottom_left: shell::COMPOSER_RADIUS,
                        bottom_right: shell::COMPOSER_RADIUS,
                    };
                }
                style
            })
            .into()
    }

    pub(crate) fn reference_context_copy(&self, request: ContextCopy) -> Option<String> {
        let session = self.sessions.get(self.active)?;
        let (session_id, expected, current) = match request {
            ContextCopy::Directory {
                session_id,
                expected,
            } => (session_id, expected, session.cwd_cache.clone()),
            ContextCopy::Command {
                session_id,
                expected,
            } => {
                let running = session.terminal.running_command_text();
                let latest = session
                    .terminal
                    .command_zones
                    .iter()
                    .rev()
                    .find_map(|zone| {
                        zone.command
                            .as_deref()
                            .filter(|command| !command.trim().is_empty())
                    });
                (
                    session_id,
                    expected,
                    context_command(false, running.or(latest)),
                )
            }
        };
        context_copy_value(
            session_id,
            session.id,
            self.reference_private_title(),
            session.managed_remote,
            &expected,
            current,
        )
    }

    pub(crate) fn reference_terminal_context_shows_git(&self) -> bool {
        self.reference_inspector_tab == InspectorTab::Context
            && self.reference_inspector_visible()
            && !self.reference_private_title()
            && self
                .sessions
                .get(self.active)
                .is_some_and(|session| !session.managed_remote)
            && !self.workspace_inspector_active()
    }

    fn reference_context_inspector(&self) -> Element<'_, Message> {
        let private = self.reference_private_title();
        let mut content = column![
            self.chrome_section("SESSION CONTEXT"),
            self.chrome_label(
                if private
                    || self
                        .sessions
                        .get(self.active)
                        .is_some_and(|session| session.managed_remote)
                {
                    self.reference_cwd()
                } else {
                    format!("Local directory · {}", self.reference_cwd())
                },
                12.0,
                false,
                false,
            ),
            self.chrome_label(
                format!(
                    "{} terminal session(s) · {} mode",
                    self.sessions.len(),
                    self.config.effective_terminal_mode()
                ),
                10.0,
                true,
                false
            ),
        ]
        .spacing(10);
        if let Some(session) = self.sessions.get(self.active) {
            let (cols, rows) = session.terminal.get_dimensions();
            content = content.push(self.chrome_label(
                format!("Terminal {} · {cols} × {rows} cells", session.id + 1),
                10.0,
                true,
                false,
            ));
            if private {
                content = content.push(self.chrome_label(
                    "Directory, repository and command details are hidden for this private tab.",
                    10.0,
                    true,
                    false,
                ));
            } else if session.managed_remote {
                content = content.push(self.chrome_label(
                    "Remote terminal. A verified remote directory is not available here. Use Files to browse a configured remote host.",
                    10.0,
                    true,
                    false,
                )).push(self.shell_button(
                    "Open Files",
                    Message::ReferenceInspector(InspectorTab::Files),
                    false,
                    false,
                ));
            } else {
                if let Some(git) = session.git_meta_cache.as_ref() {
                    content = content.push(self.chrome_label(
                        jterm_core::git_meta::format_strip(git),
                        10.0,
                        false,
                        false,
                    ));
                }
                let copy_button = |kind: ContextCopyKind, idle: &'static str, action: Message| {
                    let copied = self
                        .reference_context_copied
                        .is_some_and(|(active_kind, _)| active_kind == kind);
                    let mut btn = button(
                        self.chrome_label(
                            if copied { "Copied ✓" } else { idle },
                            11.0,
                            false,
                            false,
                        )
                        .color(if copied {
                            Color::from_rgb8(132, 232, 168)
                        } else {
                            rgb(color::CHROME_TEXT)
                        }),
                    )
                    .on_press(action)
                    .height(crate::glass_layout::chrome_control_height(
                        self.chrome_font_size(),
                    ))
                    .padding([4, 8]);
                    if copied {
                        btn = btn.style(|_theme, _status| button::Style {
                            background: Some(Color::from_rgba8(46, 160, 96, 0.2).into()),
                            text_color: Color::from_rgb8(132, 232, 168),
                            border: iced::Border {
                                color: Color::from_rgba8(88, 210, 134, 0.55),
                                width: 1.0,
                                radius: shell::CONTROL_RADIUS.into(),
                            },
                            ..Default::default()
                        });
                    } else {
                        btn = btn.style(control(false, false));
                    }
                    btn
                };
                let mut directory_actions = row![self.shell_button(
                    "Browse files",
                    Message::ReferenceInspector(InspectorTab::Files),
                    false,
                    false,
                )]
                .spacing(6);
                if let Some(cwd) = session.cwd_cache.as_ref() {
                    directory_actions = directory_actions.push(copy_button(
                        ContextCopyKind::Directory,
                        "Copy path",
                        Message::ReferenceContextCopy(ContextCopy::Directory {
                            session_id: session.id,
                            expected: cwd.clone(),
                        }),
                    ));
                }
                content = content.push(directory_actions.wrap());
                if let Some(process) = session.fg_proc_cache.as_ref() {
                    content = content.push(self.chrome_label(
                        format!("Foreground process · {process}"),
                        10.0,
                        false,
                        false,
                    ));
                }
                let running = session.terminal.running_command_text();
                let latest = session.terminal.command_zones.iter().rev().find(|zone| {
                    zone.command
                        .as_deref()
                        .is_some_and(|cmd| !cmd.trim().is_empty())
                });
                let command = context_command(
                    private,
                    running.or_else(|| latest.and_then(|zone| zone.command.as_deref())),
                );
                content = content.push(self.chrome_section(if running.is_some() {
                    "RUNNING COMMAND"
                } else {
                    "LATEST COMMAND"
                }));
                if let Some(command) = command {
                    let cmd_card = container(
                        self.chrome_label(&command, 10.0, false, false)
                            .font(iced::Font::MONOSPACE)
                            .wrapping(text::Wrapping::WordOrGlyph),
                    )
                    .width(Length::Fill)
                    .padding([6, 8])
                    .style(|theme| panel(theme, color::TERMINAL, color::DARK_BORDER, 6.0));
                    content = content.push(cmd_card).push(copy_button(
                        ContextCopyKind::Command,
                        "Copy shown command",
                        Message::ReferenceContextCopy(ContextCopy::Command {
                            session_id: session.id,
                            expected: command,
                        }),
                    ));
                } else {
                    content = content.push(self.chrome_label(
                        "No command reported by shell integration yet.",
                        10.0,
                        true,
                        false,
                    ));
                }
                let exit_text = context_exit_label(session.last_exit, session.last_duration_ms);
                let (exit_bg, exit_border, exit_fg) = match session.last_exit {
                    Some(0) => (
                        Color::from_rgba8(46, 160, 96, 0.18),
                        Color::from_rgba8(88, 210, 134, 0.45),
                        Color::from_rgb8(132, 232, 168),
                    ),
                    Some(_) => (
                        Color::from_rgba8(220, 82, 82, 0.2),
                        Color::from_rgba8(245, 118, 118, 0.48),
                        Color::from_rgb8(252, 148, 148),
                    ),
                    None => (
                        Color::from_rgba8(255, 255, 255, 0.05),
                        rgb(color::DARK_BORDER),
                        rgb(color::CHROME_MUTED),
                    ),
                };
                content = content.push(
                    container(
                        self.chrome_label(exit_text, 9.5, false, false)
                            .color(exit_fg),
                    )
                    .padding([3, 8])
                    .style(move |_| container::Style {
                        background: Some(exit_bg.into()),
                        border: iced::Border {
                            color: exit_border,
                            width: 1.0,
                            radius: 999.0.into(),
                        },
                        ..Default::default()
                    }),
                );
                if let Some(zone) = latest.filter(|zone| !zone.output_preview.is_empty()) {
                    content = content
                        .push(self.chrome_section("LATEST OUTPUT PREVIEW"))
                        .push(
                            container(
                                self.chrome_label(
                                    jterm_core::review_input::safe_multiline_display(
                                        &zone.output_preview,
                                        4096,
                                    ),
                                    9.5,
                                    true,
                                    false,
                                )
                                .font(iced::Font::MONOSPACE)
                                .wrapping(text::Wrapping::WordOrGlyph),
                            )
                            .width(Length::Fill)
                            .padding([6, 8])
                            .style(|theme| panel(theme, color::TERMINAL, color::DARK_BORDER, 6.0)),
                        );
                }
            }
        }
        content = content
            .push(self.shell_button("Open native Vim", Message::OpenVim9Ide, false, false))
            .push(self.chrome_section("AI CONTEXT SETTINGS"))
            .push(self.chrome_label(
                if self.config.ai_enabled {
                    "AI is enabled. These preferences apply when you request AI assistance."
                } else {
                    "AI is disabled. Configure a provider in Settings to use the assistant."
                },
                10.0,
                true,
                false,
            ))
            .push(
                checkbox(self.config.ai_share_command_context)
                    .label("Share command context with cloud AI")
                    .text_size(self.chrome_font_size())
                    .on_toggle(Message::SetAiShareCommandContext),
            )
            .push(
                checkbox(self.config.ai_redact_secrets)
                    .label("Redact secrets in AI-bound text")
                    .text_size(self.chrome_font_size())
                    .on_toggle(Message::SetAiRedactSecrets),
            )
            .push(self.shell_button(
                "AI settings",
                Message::ReferenceCommand(keybindings::Command::ConfigOpen),
                false,
                false,
            ));
        scrollable(container(content).padding(16).width(Length::Fill))
            .height(Length::Fill)
            .into()
    }

    fn reference_agent_inspector(&self) -> Element<'_, Message> {
        let mut content = column![self.chrome_section("AI ASSISTANT")].spacing(10);
        if let Some(session) = self.agent.session.as_ref() {
            content = content
                .push(self.chrome_label(assistant_state_label(session.state()), 12.0, false, false))
                .push(self.chrome_label(
                    format!(
                        "{} / {} turns used",
                        session.turns_used(),
                        session.max_turns()
                    ),
                    10.0,
                    true,
                    false,
                ));
            if !self.agent.provider_label.is_empty() {
                content =
                    content.push(self.chrome_label(&self.agent.provider_label, 10.0, true, false));
            }
            if let Some(bound) = self.agent.bound_session_id {
                content = content.push(self.chrome_label(
                    format!("Bound to terminal {}", bound + 1),
                    10.0,
                    true,
                    false,
                ));
            }
        } else {
            content = content.push(self.chrome_label(
                "Ask the assistant to propose shell commands. Review each command before it runs.",
                10.0,
                true,
                false,
            ));
        }
        if !self.agent.status.is_empty() {
            content = content.push(self.chrome_label(
                jterm_core::review_input::safe_multiline_display(&self.agent.status, 4096),
                10.0,
                true,
                false,
            ));
        }
        let (assistant_label, assistant_action) = if self.agent.is_open {
            ("Close assistant", Message::AgentClose)
        } else if self.config.ai_enabled || self.agent.session.is_some() {
            (
                "Open assistant",
                Message::ReferenceCommand(keybindings::Command::AgentToggle),
            )
        } else {
            (
                "Configure AI assistant",
                Message::ReferenceCommand(keybindings::Command::ConfigOpen),
            )
        };
        content = content
            .push(self.inspector_row(assistant_label, assistant_action))
            .push(self.chrome_section("PROJECT TASKS"));
        if self.config.experimental_task_sidebar {
            let inspector = crate::reference_conversation::observed_inspector(self);
            content = content
                .push(self.chrome_label(&inspector.subtitle, 10.0, true, false))
                .push(self.inspector_row("Create task", Message::TaskComposerOpen))
                .push(self.inspector_row("Open task workspace", Message::TaskPanelToggle));
            if inspector.total > 0 {
                content = content
                    .push(self.chrome_label(&inspector.title, 11.0, false, false))
                    .push(self.chrome_label(&inspector.badge, 10.0, true, false));
                for (name, value) in &inspector.metadata {
                    content = content.push(self.chrome_label(
                        format!("{name} · {value}"),
                        9.0,
                        true,
                        false,
                    ));
                }
                if let Some(step) = &inspector.current_step {
                    content = content
                        .push(self.chrome_label(&step.title, 10.0, false, false))
                        .push(self.chrome_label(&step.detail, 10.0, true, false));
                }
            }
        } else {
            content = content
                .push(self.chrome_label(
                    "Enable the Tasks dashboard in Settings to create isolated project tasks.",
                    10.0,
                    true,
                    false,
                ))
                .push(self.inspector_row(
                    "Task settings",
                    Message::ReferenceCommand(keybindings::Command::ConfigOpen),
                ));
        }
        content = content
            .push(self.chrome_section("CODING AGENT TERMINALS"))
            .push(self.chrome_label(
                "Open an installed provider CLI in a new local tab.",
                10.0,
                true,
                false,
            ));
        for provider in agent_task::AgentProvider::ALL {
            content = content.push(self.inspector_row(
                format!("Open {}", provider.display_name()),
                Message::AgentLaunch(provider),
            ));
        }
        content = content.push(self.inspector_row(
            "Open agy CLI",
            Message::ReferenceCommand(keybindings::Command::AgentLaunchAgy),
        ));
        content =
            content.push(self.inspector_row("Saved agent sessions", Message::AgentSessionsToggle));
        let existing: Element<'_, Message> =
            scrollable(container(content).padding(16).width(Length::Fill))
                .height(Length::Fill)
                .into();
        if self.eva.is_some() {
            column![self.eva_card(), existing]
                .height(Length::Fill)
                .into()
        } else {
            existing
        }
    }

    fn reference_inspector(&self) -> Element<'_, Message> {
        let width = self.reference_inspector_width();
        let workspace = (self.workspace_inspector_active()
            || matches!(
                self.reference_inspector_tab,
                InspectorTab::Changes | InspectorTab::Run
            ))
            && self.reference_inspector_tab != InspectorTab::Files;
        let selected_tab = if workspace && self.reference_inspector_tab == InspectorTab::Agent {
            InspectorTab::Run
        } else {
            self.reference_inspector_tab
        };
        let tab_width = ((width - 12.0 - 28.0 - 24.0) / 3.0).clamp(1.0, shell::INSPECTOR_TAB_WIDTH);
        let tab = |name: &'static str, value| {
            let content: Element<'_, Message> = if self.chrome_font_size() > 16.0 {
                vector_icon(
                    match value {
                        InspectorTab::Agent | InspectorTab::Run => Icon::from_key("agent"),
                        InspectorTab::Context => Icon::PanelRight,
                        InspectorTab::Files | InspectorTab::Changes => Icon::Files,
                    },
                    rgb(color::CHROME_TEXT),
                    16.0,
                )
            } else {
                self.chrome_label(name, 10.0, false, false).into()
            };
            tooltip(
                button(container(content).center_x(Length::Fill))
                    .on_press(Message::ReferenceInspector(value))
                    .width(tab_width)
                    .height(crate::glass_layout::chrome_control_height(
                        self.chrome_font_size(),
                    ))
                    .padding([4, 5])
                    .style(control(selected_tab == value, false)),
                self.chrome_label(name, 10.0, false, false),
                tooltip::Position::Bottom,
            )
        };
        let header = container(
            row![
                tab(
                    if workspace { "Changes" } else { "Agent" },
                    if workspace {
                        InspectorTab::Changes
                    } else {
                        InspectorTab::Agent
                    }
                ),
                tab("Context", InspectorTab::Context),
                tab(
                    if workspace { "Run" } else { "Files" },
                    if workspace {
                        InspectorTab::Run
                    } else {
                        InspectorTab::Files
                    }
                ),
                Space::new().width(Length::Fill),
                tooltip(
                    button(vector_icon(Icon::Close, rgb(color::CHROME_MUTED), 14.0))
                        .on_press(Message::ReferenceInspectorToggle)
                        .width(28)
                        .height(28)
                        .padding(0)
                        .style(control(false, false)),
                    self.chrome_label("Close inspector", 10.0, false, false),
                    tooltip::Position::Left,
                )
            ]
            .spacing(6)
            .align_y(iced::Alignment::Center),
        )
        .height(72.0_f32.min(self.reference_layout().header.height))
        .padding([2, 6])
        .align_y(iced::Alignment::Center);
        let body: Element<'_, Message> = match selected_tab {
            InspectorTab::Changes | InspectorTab::Run => self.workspace_inspector(selected_tab),
            InspectorTab::Files => mouse_area(
                self.font_zoom_region(font_zoom::Group::Chrome, self.file_preview_view()),
            )
            .on_enter(Message::SidebarHover(true))
            .on_exit(Message::SidebarHover(false))
            .into(),
            InspectorTab::Context if workspace => agent_task_ui::report_input_focus(
                self.workspace_inspector(selected_tab),
                self.agent_sessions.context_input_focused,
                Message::WorkspaceContextFocus,
            ),
            InspectorTab::Context => self.reference_context_inspector(),
            InspectorTab::Agent
                if self.config.experimental_task_sidebar
                    && self.sidebar_panel == SidebarPanel::Tasks =>
            {
                // Unconsumed arrows/Tab/Enter from task text fields must not
                // reach the native terminal behind the new inspector.
                agent_task_ui::report_input_focus(
                    self.sidebar_tasks_view(),
                    self.task_panel.input_focused,
                    Message::TaskInputFocus,
                )
            }
            InspectorTab::Agent => {
                let fixture = jterm_core::reference_conversation::fixture_enabled();
                if fixture {
                    crate::reference_conversation::inspector_view(
                        &jterm_core::reference_conversation::acceptance_fixture().inspector,
                        true,
                        self.chrome_font_size(),
                        self.reference_layout().center.height
                            - 72.0_f32.min(self.reference_layout().header.height),
                    )
                } else {
                    self.reference_agent_inspector()
                }
            }
        };
        let drawer = self.reference_layout().inspector.is_none();
        container(column![header, body].height(Length::Fill))
            .width(width)
            .height(Length::Fill)
            .style(move |theme| {
                let mut style = panel(
                    theme,
                    color::INSPECTOR,
                    color::DARK_BORDER,
                    shell::CARD_RADIUS,
                );
                if drawer {
                    // The drawer covers a live canvas. Keep that canvas from
                    // showing through material fields and their reading space.
                    style.background = Some(rgb(color::INSPECTOR).into());
                }
                style
            })
            .into()
    }

    fn reference_eva_work_card(&self) -> Element<'_, Message> {
        container(opaque(
            scrollable(self.eva_card())
                .width(Length::Fill)
                .height(Length::Fill),
        ))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|theme| {
            let mut style = panel(
                theme,
                color::INSPECTOR,
                color::DARK_BORDER,
                shell::CARD_RADIUS,
            );
            let [r, g, b] = color::INSPECTOR;
            style.background = Some(Color::from_rgb8(r, g, b).into());
            style
        })
        .into()
    }

    pub(crate) fn reference_input_metrics(
        &self,
    ) -> Option<crate::native_input_surface::DockMetrics> {
        self.live_input_metrics()
            .or_else(|| self.held_input_metrics())
    }

    /// A command that just took the prompt keeps the input strip until its
    /// next prompt docks, a TUI takes the pane, or the hold expires.
    fn held_input_metrics(&self) -> Option<crate::native_input_surface::DockMetrics> {
        let hold = self.input_dock_hold?;
        hold.generation?;
        (self.sessions.get(self.active)?.id == hold.session_id && self.input_dock_hold_eligible())
            .then_some(hold.metrics)
    }

    /// The prompt left the input while the transcript is still the chat plan:
    /// a command running on the primary screen, or the gap between D and the
    /// next A. Fullscreen and mouse applications get the pane immediately, and
    /// a prompt too tall to dock is not held either.
    fn input_dock_hold_eligible(&self) -> bool {
        if !self.config.is_card_mode() || self.is_split() {
            return false;
        }
        let Some(session) = self.sessions.get(self.active) else {
            return false;
        };
        let rows = session.projection.chat_rows();
        !session.transcript_read_only()
            && !self.vim9_tabs.contains_key(&session.id)
            && !session.terminal.chat_session_state().alternate_screen
            && !rows.is_empty()
            && !rows
                .iter()
                .any(|row| row.role == crate::chat_mode::ChatRole::Composer)
    }

    /// Runs after every update, before the PTY budget sync. Returns the
    /// generation to expire after INPUT_DOCK_HOLD when a hold starts.
    pub(crate) fn sync_input_dock_hold(&mut self) -> Option<u64> {
        let active = self.sessions.get(self.active).map(|session| session.id);
        if let Some(metrics) = self.live_input_metrics() {
            self.input_dock_hold = active.map(|session_id| InputDockHold {
                session_id,
                metrics,
                generation: None,
            });
            return None;
        }
        let hold = self.input_dock_hold.take()?;
        if Some(hold.session_id) != active || !self.input_dock_hold_eligible() {
            return None;
        }
        if hold.generation.is_some() {
            self.input_dock_hold = Some(hold);
            return None;
        }
        self.input_dock_hold_generation = self.input_dock_hold_generation.wrapping_add(1);
        let generation = self.input_dock_hold_generation;
        self.input_dock_hold = Some(InputDockHold {
            generation: Some(generation),
            ..hold
        });
        Some(generation)
    }

    pub(crate) fn expire_input_dock_hold(&mut self, generation: u64) {
        if self
            .input_dock_hold
            .is_some_and(|hold| hold.generation == Some(generation))
        {
            self.input_dock_hold = None;
        }
    }

    fn live_input_metrics(&self) -> Option<crate::native_input_surface::DockMetrics> {
        if !self.config.is_card_mode() || self.is_split() {
            return None;
        }
        let session = self.sessions.get(self.active)?;
        if session.transcript_read_only() || self.vim9_tabs.contains_key(&session.id) {
            return None;
        }
        let dock = session
            .projection
            .chat_rows()
            .iter()
            .position(|row| row.role == crate::chat_mode::ChatRole::Composer)?;
        let last_raw = session
            .projection
            .chat_rows()
            .iter()
            .enumerate()
            .rev()
            .find(|(row, kind)| {
                kind.role == crate::chat_mode::ChatRole::Composer
                    && matches!(
                        session.projection.row_kinds().get(*row),
                        Some(terminal::ProjectedRowKind::Raw)
                    )
            })
            .map(|(row, _)| row)
            .unwrap_or(dock);
        // The projection pads a live composer to CHAT_MIN_INPUT_ROWS only
        // while the grid has a row below the prompt. Counting that padding
        // made a one-row prompt (bash over SSH) one row tall on the last PTY
        // row and two rows tall one row higher. Docking moves the prompt
        // between those cases, so the input switched heights on every
        // update. Apply the floor here so only the prompt decides the height.
        let rows = (last_raw.max(session.cursor.0).saturating_sub(dock) + 1)
            .max(terminal::CHAT_MIN_INPUT_ROWS);
        let layout = self.reference_layout();
        let reading_bar = self.block_reading_bar_height();
        let recovery = self.startup_recovery.banner_height(self.chrome_font_size());
        let cap = layout.input_cap(reading_bar, recovery);
        let metrics = crate::native_input_surface::dock_metrics(
            if self.config.is_chat_mode() {
                rows.max(3)
            } else {
                rows
            },
            self.metrics.cell_h,
            cap,
            if self.config.is_block_mode() { 2 } else { 1 },
        );
        // Docking shrinks the PTY. The resized projection must still pass
        // chat_plan_key's oversized-prompt guard; otherwise the dock vanishes,
        // the PTY grows, and the same prompt docks again on the next update.
        // Decide against the prospective budget before changing either one.
        let raw = layout
            .native_budget(reading_bar, recovery, Some(metrics.input_height))
            .raw;
        let (_, native_rows) = self
            .metrics
            .grid_size(raw.width - terminal_view::SCROLLBAR_WIDTH, raw.height);
        (rows.saturating_add(2) < native_rows).then_some(metrics)
    }

    pub(crate) fn reference_native_budget(&self) -> crate::glass_layout::NativeBudget {
        crate::native_viewport::native_budget(
            self.reference_layout(),
            self.block_reading_bar_height(),
            self.startup_recovery.banner_height(self.chrome_font_size()),
            self.reference_input_metrics()
                .map(|metrics| metrics.input_height),
        )
    }

    fn history_has_welcome(&self, session: &Session, dock: usize) -> bool {
        !self.config.is_chat_mode()
            && session.entry != terminal_entry::Phase::Dismissed
            && session.view_attachment.attached()
            && session.terminal.preedit_text.is_empty()
            && session.terminal.command_zones.is_empty()
            && session.terminal.agent_prompt_status().is_ready()
            && session
                .projection
                .row_view()
                .iter()
                .take(dock)
                .all(|row| row.iter().all(|cell| cell.character.is_whitespace()))
    }

    fn wallpaper_playback(&self) -> terminal_entry::Playback {
        let active =
            self.focused && self.terminal_overlays_clear() && !self.reference_eva_full_width();
        let animate =
            self.config.wallpaper_animation && !self.organism_motion_control.system_reduced();
        self.wallpaper_clock.playback(active, animate)
    }

    /// Keep the workspace scene out of the expanded welcome canvas, even while
    /// a modal has paused the welcome clock.
    pub(crate) fn expanded_welcome_visible(&self) -> bool {
        let Some(session) = self.sessions.get(self.active) else {
            return false;
        };
        if session.entry != terminal_entry::Phase::Welcome
            || self.is_split()
            || !self.config.is_card_mode()
            || self.vim9_tabs.contains_key(&session.id)
            || jterm_core::reference_conversation::fixture_enabled()
        {
            return false;
        }
        let Some(dock) = session
            .projection
            .chat_rows()
            .iter()
            .position(|row| row.role == crate::chat_mode::ChatRole::Composer)
        else {
            return false;
        };
        if !self.history_has_welcome(session, dock) {
            return false;
        }
        let budget = self.reference_native_budget();
        budget.editor.is_some()
            && terminal_entry::expanded(
                budget.raw.width,
                budget.raw.height,
                session.entry,
                self.chrome_font_size() / 14.0,
            )
    }

    pub(crate) fn uses_workspace_wallpaper(&self, session: &Session) -> bool {
        self.config.workspace_wallpaper
            && session.view_attachment.attached()
            && session.terminal.background_override().is_none()
            && !self.vim9_tabs.contains_key(&session.id)
            && !self.image_presentation_blocked.contains(&session.id)
            && !jterm_core::reference_conversation::fixture_enabled()
            && !self.expanded_welcome_visible()
    }

    /// Wrap after the dock has partitioned input and history. A split has no
    /// translated dock, so wrap each leaf instead. Alternate-screen clients
    /// retain the wallpaper behind default cells; OSC 11 and native editors own
    /// their backdrop. Keep the terminal at the same child index throughout.
    pub(crate) fn with_terminal_wallpaper<'a>(
        &self,
        terminal: Element<'a, Message>,
        session: &Session,
    ) -> Element<'a, Message> {
        let wallpaper = if self.uses_workspace_wallpaper(session) {
            terminal_entry::workspace(
                self.config.welcome_theme,
                self.theme.terminal.background,
                self.config.opacity,
                self.wallpaper_playback(),
                session.transcript_canvas.last_scroll(),
                session.last_plain_echo,
            )
        } else {
            Space::new().width(Length::Fill).height(Length::Fill).into()
        };
        stack![terminal].push_under(wallpaper).into()
    }

    pub(crate) fn reference_terminal_surface<'a>(
        &'a self,
        terminal: Element<'a, Message>,
    ) -> Element<'a, Message> {
        if !self.config.is_card_mode() {
            return terminal;
        }
        macro_rules! direct {
            () => {
                crate::native_input_surface::surface(
                    terminal,
                    None,
                    None,
                    "",
                    self.reference_native_budget().raw.height,
                )
            };
        }
        let Some(session) = self.sessions.get(self.active) else {
            return direct!();
        };
        if self.is_split() {
            return direct!();
        }
        if self.vim9_tabs.contains_key(&session.id) {
            return direct!();
        }
        let Some(dock) = session
            .projection
            .chat_rows()
            .iter()
            .position(|row| row.role == crate::chat_mode::ChatRole::Composer)
        else {
            if self.held_input_metrics().is_some() {
                let budget = self.reference_native_budget();
                return crate::native_input_surface::held_surface(
                    terminal,
                    budget.input_height,
                    budget.raw.height,
                );
            }
            return direct!();
        };
        let margin = if session.transcript_canvas.enabled() && session.projection.has_canvas_head()
        {
            self.metrics.cell_h
        } else {
            0.0
        };
        let last_raw = session
            .projection
            .chat_rows()
            .iter()
            .enumerate()
            .rev()
            .find(|(row, kind)| {
                kind.role == crate::chat_mode::ChatRole::Composer
                    && matches!(
                        session.projection.row_kinds().get(*row),
                        Some(terminal::ProjectedRowKind::Raw)
                    )
            })
            .map(|(row, _)| row)
            .unwrap_or(dock);
        let needed_rows = last_raw.max(session.cursor.0).saturating_sub(dock) + 1;
        let Some(dock_metrics) = self.reference_input_metrics() else {
            return direct!();
        };
        let budget = self.reference_native_budget();
        debug_assert_eq!(dock_metrics.input_height, budget.input_height);
        log::debug!(target: "frost::reference_tools", "native_dock rows={} cell_h={} padding={} height={} visible_rows={}",
            needed_rows, self.metrics.cell_h, dock_metrics.vertical_padding,
            dock_metrics.input_height, dock_metrics.visible_rows);
        // Very long drafts scroll inside this bounded native input surface.
        // Pick an origin that includes the actual caret, rather than clipping
        // the first two rows while an IME edits below them.
        let visible_start = dock.max(
            session
                .cursor
                .0
                .saturating_add(1)
                .saturating_sub(dock_metrics.visible_rows),
        );
        let dock_y = self.metrics.padding + visible_start as f32 * self.metrics.cell_h - margin;
        let history = if jterm_core::reference_conversation::fixture_enabled() {
            Some(crate::reference_conversation::conversation_view(
                &jterm_core::reference_conversation::acceptance_fixture(),
                self.effective_font_size(),
            ))
        } else if self.history_has_welcome(session, dock) {
            terminal_entry::view(
                session.id,
                session.entry,
                budget.raw.width,
                budget.raw.height,
                self.chrome_font_size() / 14.0,
                &self.keybindings,
                self.config.show_welcome_on_startup,
                self.config.workspace_wallpaper,
                self.config.welcome_theme,
                self.wallpaper_playback(),
                self.welcome_picker
                    .filter(|(id, _)| *id == session.id)
                    .map(|(_, theme)| theme),
            )
        } else {
            None
        };
        crate::native_input_surface::surface(
            terminal,
            history,
            Some(crate::native_input_surface::Dock {
                y: dock_y,
                history_end_y: self.metrics.padding + dock as f32 * self.metrics.cell_h - margin,
                input_height: dock_metrics.input_height,
                vertical_padding: dock_metrics.vertical_padding,
            }),
            "",
            budget.raw.height,
        )
    }

    pub(crate) fn trace_reference_tools(&self, event: &str) {
        if let Some(session) = self.sessions.get(self.active) {
            log::debug!(target: "frost::reference_tools", "{event} open={} raw={:?} position_rows={} following={} projection={:?}",
                self.reference_tools_selection.is_some(), self.reference_native_budget().raw,
                session.transcript_canvas.position_rows(), session.transcript_canvas.following(), session.projection.key());
        }
    }

    /// Opt-in transition metadata only: no command, task, file or output text.
    pub(crate) fn trace_reference_inspector(&self, event: &str) {
        if !log::log_enabled!(target: "frost::reference_inspector", log::Level::Debug) {
            return;
        }
        if let Some(session) = self.sessions.get(self.active) {
            let anchor = (0..session.projection.row_view().len()).find_map(|row| {
                session
                    .projection
                    .view_to_raw(terminal::ViewportCell { row, col: 0 })
            });
            log::debug!(target: "frost::reference_inspector",
                "{event} open={} drawer={} visible={} tab={:?} center={:?} session={} bash_pid={} tabs={} active_tab={} position_rows={} following={} anchor={:?} input_active={}",
                self.reference_inspector_open, self.reference_inspector_drawer,
                self.reference_inspector_visible(), self.reference_inspector_tab,
                self.reference_layout().center, session.id, session.child_pid,
                self.tabs.len(), self.active_tab, session.transcript_canvas.position_rows(),
                session.transcript_canvas.following(), anchor, self.terminal_input_active());
        }
    }

    fn reference_tools_popover(&self) -> Element<'_, Message> {
        use jterm_core::reference_popup as popup;
        let border = self.c_border();
        let muted = self.c_text_dim();
        let mut rows = column![];
        for (index, item) in popup::COMMANDS.iter().enumerate() {
            if item.separator_before {
                rows = rows.push(container(Space::new().height(1)).width(Length::Fill).style(
                    move |_| container::Style {
                        background: Some(border.into()),
                        ..Default::default()
                    },
                ));
            }
            let selected = self.reference_tools_selection == Some(index);
            let fg = if item.placeholder {
                muted
            } else {
                self.c_text()
            };
            let row = button(
                row![
                    vector_icon(Icon::from_key(item.icon_key), fg, popup::ICON_SIZE),
                    self.chrome_label(item.title, 10.0, false, false).color(fg),
                    Space::new().width(Length::Fill),
                    self.chrome_label(item.description, 9.0, true, false)
                        .color(muted)
                ]
                .spacing(8)
                .align_y(iced::Alignment::Center),
            )
            .height(popup::ROW_HEIGHT)
            .width(Length::Fill)
            .padding([5, 7])
            .on_press_maybe((!item.placeholder).then_some(Message::ReferenceToolsChoose(index)))
            .style(move |_, status| theme::popup_button_style(&self.theme, selected, status));
            rows = rows.push(mouse_area(row).on_enter(Message::ReferenceToolsSelect(index)));
        }
        let mut extra_rows = 0;
        if let Some(session) = self.sessions.get(self.active) {
            if session.view_attachment.attached() && !self.vim9_tabs.contains_key(&session.id) {
                rows = rows.push(
                    button("Detach terminal view")
                        .on_press(Message::ChangeTerminalView(
                            session.view_attachment.ticket(),
                            false,
                        ))
                        .width(Length::Fill)
                        .height(popup::ROW_HEIGHT),
                );
                extra_rows += 1;
            }
            let target = crate::observer::Target::capture(session.id, &session.ime_identity);
            rows = rows.push(
                button(text(format!("Open read-only observer · pane {}", session.id + 1)).size(12))
                    .on_press_maybe(
                        (self.observers.len() < crate::observer::MAX_VIEWS)
                            .then_some(Message::OpenObserver(target)),
                    )
                    .width(Length::Fill)
                    .height(popup::ROW_HEIGHT),
            );
            extra_rows += 1;
        }
        let menu = container(rows)
            .width(popup::WIDTH)
            .padding(popup::PADDING)
            .style(self.popup_style());
        let layout = self.reference_layout();
        let left = (layout.center.x + shell::COMPOSER_INSET + 270.0)
            .min((self.win_size.width - popup::WIDTH - 8.0).max(0.0));
        let height = (popup::COMMANDS.len() + extra_rows) as f32 * popup::ROW_HEIGHT
            + 2.0 * popup::PADDING
            + 1.0;
        let top = (layout.composer.y + shell::COMPOSER_CONTROL_BOTTOM - 8.0 - height)
            .max(shell::TITLEBAR_HEIGHT);
        container(opaque(menu))
            .padding(iced::Padding {
                left,
                top,
                ..iced::Padding::ZERO
            })
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    pub(crate) fn reference_workspace<'a>(
        &'a self,
        terminal: Element<'a, Message>,
    ) -> Element<'a, Message> {
        use crate::glass_shell_tokens as glass;
        let layout = self.reference_layout();
        let eva_full = self.reference_eva_full_width();
        let recovery_height = self.startup_recovery.banner_height(self.chrome_font_size());
        let budget = self.reference_native_budget();
        let main_bottom = (self.win_size.height - layout.center.bottom()).max(0.0);
        let navigation_bottom = (self.win_size.height - layout.rail.bottom()).max(0.0);
        let paper = Theme::rgb_to_color32(self.theme.terminal.background);
        let terminal = container(terminal)
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true)
            // The dock and history are clips of one terminal. The editor
            // changes geometry only, never the terminal's background.
            .style(move |theme| container::Style {
                background: Some(
                    Color {
                        a: theme.palette().background.a,
                        ..paper
                    }
                    .into(),
                ),
                ..Default::default()
            });
        let pane = container(terminal)
            .padding(iced::Padding {
                top: glass::TERMINAL_TOP_GAP,
                right: layout.terminal_right_inset(),
                bottom: if budget.editor.is_some() {
                    0.0
                } else {
                    glass::TERMINAL_FOOTER_GAP
                },
                left: glass::TERMINAL_INSET_LEFT,
            })
            .height(Length::Fill);
        let tools = container(self.reference_tools())
            .padding(iced::Padding {
                left: glass::TOOLBAR_INSET_LEFT,
                right: glass::TOOLBAR_INSET_RIGHT,
                ..iced::Padding::ZERO
            })
            .height(layout.composer.height);
        // One accent outline (with a soft outer ring) around the docked prompt
        // and its tools. Purely decorative: it holds no input or hit areas.
        let ring = budget.composer;
        let accent = rgb(color::ACCENT);
        let radius = shell::COMPOSER_RADIUS;
        let glow = container(
            container(Space::new().width(Length::Fill).height(Length::Fill))
                .width(ring.width)
                .height(ring.height)
                .style(move |_| container::Style {
                    border: iced::Border {
                        color: accent.scale_alpha(0.8),
                        width: 1.5,
                        radius: radius.into(),
                    },
                    ..Default::default()
                }),
        )
        .padding(3)
        .style(move |_| container::Style {
            border: iced::Border {
                color: accent.scale_alpha(0.18),
                width: 3.0,
                radius: (radius + 3.0).into(),
            },
            ..Default::default()
        });
        let glow = container(glow).padding(iced::Padding {
            top: (ring.y - layout.center.y - 3.0).max(0.0),
            left: (ring.x - layout.center.x - 3.0).max(0.0),
            ..iced::Padding::ZERO
        });
        // A resumed CLI owns its input even before it enters the alternate
        // screen. Its central PTY must never gain a second Send/Stop bar.
        let cli_owns_input = self.sessions.get(self.active).is_some_and(|session| {
            session.terminal.is_alt_buffer_active() || self.agent_sessions.owns_terminal(session.id)
        });
        let show_tools = self.config.is_card_mode()
            && self.codex_ide.is_none()
            && !self.ai_chats.is_open
            && self.agent_sessions.workspace_task.is_none()
            && !cli_owns_input;
        let mut center_content = column![
            self.font_zoom_region(font_zoom::Group::Chrome, self.reference_header()),
            pane
        ]
        .height(Length::Fill);
        if show_tools {
            center_content = center_content.push(tools);
        }
        // Leaving an alternate-screen pane can reveal the toolbar during a
        // focus click. Keep the pane's widget tree alive through button-up.
        let center_content = crate::widget_identity_scope::transient_overlay(
            center_content.into(),
            show_tools.then(|| glow.into()),
        );
        let center = container(center_content)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|theme| {
                panel(
                    theme,
                    color::CANVAS,
                    color::DARK_BORDER,
                    glass::PANEL_RADIUS,
                )
            });
        let mut body = row![column![
            self.font_zoom_region(font_zoom::Group::Chrome, self.reference_rail()),
            Space::new().height(navigation_bottom)
        ]
        .width(layout.rail.width)
        .height(Length::Fill)]
        .height(Length::Fill);
        body = body.push(
            column![Space::new().height(Length::Fill)]
                .width(
                    layout
                        .navigation
                        .map_or(layout.center.x - layout.rail.right(), |nav| nav.width),
                )
                .height(Length::Fill),
        );
        body = body.push(
            column![
                Space::new().height(glass::MAIN_TOP - glass::TOPBAR_HEIGHT),
                center,
                Space::new().height(main_bottom)
            ]
            .width(Length::Fill)
            .height(Length::Fill),
        );
        if let Some(inspector) = layout.inspector {
            body = body.push(
                column![
                    Space::new().height(glass::MAIN_TOP - glass::TOPBAR_HEIGHT),
                    self.reference_resize_grip(
                        crate::sidebar_resize::Side::Inspector,
                        glass::INSPECTOR_GAP
                    ),
                    Space::new().height(main_bottom)
                ]
                .width(glass::INSPECTOR_GAP)
                .height(Length::Fill),
            );
            body = body.push(
                column![
                    Space::new().height(glass::MAIN_TOP - glass::TOPBAR_HEIGHT),
                    self.font_zoom_region(
                        font_zoom::Group::Chrome,
                        if self.eva_work_card_open() && !eva_full {
                            self.reference_eva_work_card()
                        } else {
                            self.reference_inspector()
                        },
                    ),
                    Space::new().height(main_bottom)
                ]
                .width(inspector.width)
                .height(Length::Fill),
            );
        }
        let body = container(body)
            .padding(iced::Padding {
                left: glass::OUTER_LEFT,
                right: glass::OUTER_RIGHT,
                ..iced::Padding::ZERO
            })
            .height(Length::Fill);
        let mut workspace =
            column![self.font_zoom_region(font_zoom::Group::Chrome, self.reference_topbar())];
        if let Some(banner) = self.session_recovery_banner() {
            workspace = workspace.push(banner);
        }
        let workspace: Element<'_, Message> = workspace
            .push(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        let (dismiss, inspector): (Element<'_, Message>, Element<'_, Message>) = if layout
            .inspector
            .is_none()
            && self.reference_inspector_visible()
        {
            let dismiss = container(
                button(Space::new().width(Length::Fill).height(Length::Fill))
                    .on_press(Message::ReferenceInspectorToggle)
                    .padding(0)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(|_, _| button::Style {
                        background: Some(Color::from_rgba(0.02, 0.04, 0.09, 0.18).into()),
                        ..Default::default()
                    }),
            )
            .padding(iced::Padding {
                top: layout.titlebar.height + recovery_height,
                left: layout.rail.right(),
                ..iced::Padding::ZERO
            })
            .width(Length::Fill)
            .height(Length::Fill);
            let inspector = container(
                // Disabled controls and empty drawer space must not
                // activate the dismiss layer or terminal underneath.
                opaque(
                    row![
                        self.reference_resize_grip(
                            crate::sidebar_resize::Side::Inspector,
                            glass::INSPECTOR_GAP
                        ),
                        self.font_zoom_region(font_zoom::Group::Chrome, self.reference_inspector()),
                    ]
                    .width(self.reference_inspector_width() + glass::INSPECTOR_GAP),
                ),
            )
            .padding(iced::Padding {
                top: layout.center.y + recovery_height,
                right: glass::OUTER_RIGHT,
                bottom: main_bottom,
                ..iced::Padding::ZERO
            })
            .align_right(Length::Fill)
            .height(Length::Fill);
            (dismiss.into(), inspector.into())
        } else {
            (
                Space::new().width(0).height(0).into(),
                Space::new().width(0).height(0).into(),
            )
        };
        // Constant base index preserves the native terminal/model through toggles.
        let workspace = crate::native_popup_surface::layers(workspace, dismiss, inspector);
        let eva_overlay: Element<'_, Message> = if eva_full {
            self.font_zoom_region(font_zoom::Group::Chrome, self.reference_eva_work_card())
        } else {
            Space::new().into()
        };
        let eva_rect = iced::Rectangle {
            x: layout.center.x,
            y: layout.center.y + recovery_height,
            width: (self.win_size.width - layout.center.x - glass::OUTER_RIGHT).max(0.0),
            height: (layout.center.height - recovery_height).max(0.0),
        };
        let workspace = crate::workspace_navigation_surface::surface(
            workspace,
            Space::new().into(),
            eva_overlay,
            crate::workspace_navigation_surface::Placement {
                panel: eva_rect,
                backdrop: eva_rect,
                visible: eva_full,
                drawer: eva_full,
            },
            None,
            false,
        );
        let drawer = self.reference_navigation_drawer_visible();
        let navigation_width = self.reference_navigation_width();
        let mut navigation = stack![container(self.reference_navigation())
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |theme| {
                let mut style = panel(
                    theme,
                    color::NAVIGATION,
                    color::DARK_BORDER,
                    glass::PANEL_RADIUS,
                );
                if drawer {
                    // The drawer covers live controls, so its glass must be opaque.
                    let [r, g, b] = color::NAVIGATION;
                    style.background = Some(Color::from_rgb8(r, g, b).into());
                }
                style
            })];
        if layout.navigation.is_some() {
            // Keep the resize target inside the dock's border.
            navigation = navigation.push(
                container(self.reference_resize_grip(
                    crate::sidebar_resize::Side::Navigation,
                    glass::NAVIGATION_RESIZE_GRIP_WIDTH,
                ))
                .align_right(Length::Fill)
                .height(Length::Fill),
            );
        }
        let navigation = self.font_zoom_region(font_zoom::Group::Chrome, opaque(navigation));
        let backdrop = button(Space::new().width(Length::Fill).height(Length::Fill))
            .on_press(Message::ReferenceNavigationClose)
            .padding(0)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_, _| button::Style {
                background: Some(Color::from_rgba(0.02, 0.04, 0.09, 0.18).into()),
                ..Default::default()
            });
        let workspace = crate::workspace_navigation_surface::surface(
            workspace,
            backdrop.into(),
            navigation,
            crate::workspace_navigation_surface::Placement {
                panel: iced::Rectangle {
                    x: layout.rail.right(),
                    y: layout.rail.y + recovery_height,
                    width: navigation_width,
                    height: (layout.rail.height - recovery_height).max(0.0),
                },
                backdrop: iced::Rectangle {
                    x: layout.rail.right(),
                    y: layout.titlebar.height + recovery_height,
                    width: (self.win_size.width - layout.rail.right()).max(0.0),
                    height: (self.win_size.height - layout.titlebar.height - recovery_height)
                        .max(0.0),
                },
                visible: layout.navigation.is_some() || drawer,
                drawer,
            },
            Some(|message, point| match message {
                Message::TabMenuOpen(tab, _) => Message::TabMenuOpen(tab, point),
                message => message,
            }),
            self.pane_drag.is_some() || self.dragging_tab.is_some(),
        );
        let (dismiss, menu): (Element<'_, Message>, Element<'_, Message>) =
            if self.reference_tools_selection.is_some() {
                let dismiss = button(Space::new().width(Length::Fill).height(Length::Fill))
                    .on_press(Message::ReferenceToolsClose)
                    .padding(0)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(|_, _| button::Style::default())
                    .into();
                (dismiss, self.reference_tools_popover())
            } else {
                (
                    Space::new().width(0).height(0).into(),
                    Space::new().width(0).height(0).into(),
                )
            };
        crate::native_font_probe::observe(crate::native_popup_surface::layers(
            workspace, dismiss, menu,
        ))
    }
}

#[cfg(test)]
mod panel_tests {
    use super::*;

    #[test]
    fn editor_ink_preserves_a_legible_accent_on_light_and_dark_surfaces() {
        use crate::jvide_heading::Emphasis;
        for theme in [iced::Theme::Light, iced::Theme::Dark] {
            let mut palette = theme.palette();
            let surface = palette.background;
            let clean = editor_ink(Emphasis::Shell, palette, surface);
            let dirty = editor_ink(Emphasis::Unsaved, palette, surface);
            assert_eq!(clean, palette.text);
            assert_ne!(dirty, clean);
            assert!(dirty.relative_contrast(surface) >= 4.5);
            palette.primary = surface;
            let ink = editor_ink(Emphasis::Unsaved, palette, surface);
            assert!(ink.relative_contrast(surface) >= 4.5);
            palette.primary = palette.text;
            assert_eq!(
                editor_ink(Emphasis::Unsaved, palette, surface),
                palette.text
            );
        }
    }

    #[test]
    fn workspace_picker_keeps_all_tabs_scrollable_within_the_window() {
        assert_eq!(
            tab_switcher_panel_size(Size::new(1280.0, 900.0)),
            Size::new(500.0, 420.0)
        );
        assert_eq!(
            tab_switcher_panel_size(Size::new(300.0, 240.0)),
            Size::new(268.0, 208.0)
        );
        assert_eq!(
            tab_switcher_panel_size(Size::new(0.0, 0.0)),
            Size::new(1.0, 1.0)
        );
    }

    #[test]
    fn private_context_never_exposes_a_command_or_a_copy_payload() {
        let command = "deploy --token=private /sensitive/workspace";
        assert_eq!(context_command(true, Some(command)), None);
        assert_eq!(context_command(false, None), None);
        assert_eq!(context_command(false, Some("  ")), None);
        assert_eq!(
            context_command(false, Some("cargo test")),
            Some("cargo test".into())
        );
    }

    #[test]
    fn context_command_bounds_unicode_and_makes_controls_visible() {
        let rendered = context_command(false, Some("echo safe\u{202e}\n\u{1b}hidden")).unwrap();
        assert!(!rendered.contains('\u{202e}'));
        assert!(!rendered.contains('\n'));
        assert!(!rendered.contains('\u{1b}'));
        assert!(rendered.contains('\u{fffd}'));
        let rendered = context_command(false, Some(&"界".repeat(4096))).unwrap();
        assert!(rendered.len() <= 4096);
        assert!(rendered.ends_with('…'));
    }

    #[test]
    fn context_copy_rejects_stale_private_remote_and_changed_values() {
        let current = Some("/workspace/project".to_owned());
        assert_eq!(
            context_copy_value(2, 2, false, false, "/workspace/project", current.clone()),
            current
        );
        assert_eq!(
            context_copy_value(2, 3, false, false, "/workspace/project", current.clone()),
            None
        );
        assert_eq!(
            context_copy_value(2, 2, true, false, "/workspace/project", current.clone()),
            None
        );
        assert_eq!(
            context_copy_value(2, 2, false, true, "/workspace/project", current.clone()),
            None
        );
        assert_eq!(
            context_copy_value(2, 2, false, false, "/old/project", current),
            None
        );
        assert_eq!(
            context_copy_value(2, 2, false, false, "/workspace/project", None),
            None
        );
    }

    #[test]
    fn context_distinguishes_unknown_exit_from_success_and_failure() {
        assert_eq!(context_exit_label(None, None), "No recorded command exit");
        assert_eq!(
            context_exit_label(Some(0), Some(1250)),
            "Last command succeeded · exit 0 · 1.25s"
        );
        assert_eq!(
            context_exit_label(Some(7), None),
            "Last command exited with 7"
        );
    }

    #[test]
    fn assistant_activity_tracks_real_approval_and_completion_states() {
        let mut session = jterm_core::agent::AgentSession::new(4);
        assert_eq!(assistant_state_label(session.state()), "Ready for a task");
        session.submit_user("inspect the directory").unwrap();
        assert_eq!(
            assistant_state_label(session.state()),
            "Waiting for the model"
        );
        session
            .accept_model_reply(r#"{"action":"run","command":"pwd"}"#)
            .unwrap();
        assert_eq!(
            assistant_state_label(session.state()),
            "Command awaiting your approval"
        );
        session.cancel();
        assert_eq!(assistant_state_label(session.state()), "Session cancelled");

        let mut completed = jterm_core::agent::AgentSession::new(4);
        completed.submit_user("finish").unwrap();
        completed
            .accept_model_reply(r#"{"action":"done","message":"complete"}"#)
            .unwrap();
        assert_eq!(assistant_state_label(completed.state()), "Task completed");
    }
}
