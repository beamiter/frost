//! Explicit remote observations and reviewed project viewport attachments.
use crate::{Frost, Message};
use iced::widget::canvas;
use iced::widget::{
    button, column, container, mouse_area, opaque, row, scrollable, stack, text, text_input, Space,
};
use iced::{Color, Element, Length, Point, Rectangle, Size};
use jterm_core::agent_workspace::{
    controllers::project::ProjectWorkspace, ConversationKind, ProjectWorkingSetState,
    WorkspaceViewportOperation as Operation,
};
use jterm_core::agent_workspace::{ConversationId, WorkspaceSearchHit};
use jterm_protocol::terminal::WireFrame;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(crate) struct RemotePanel {
    pub(crate) open: bool,
    pub(crate) alias: String,
    pub(crate) executable: String,
    pub(crate) host_id: String,
    pub(crate) query: String,
    pub(crate) generation: u64,
    pub(crate) target: String,
    pub(crate) reader: crate::workspace_remote::RemoteWorkspace,
    pub(crate) project: ProjectWorkspace,
    root: String,
    terminal_rows: String,
    terminal_cols: String,
    notice: Option<String>,
    painted: Arc<Mutex<Option<(u32, u32)>>>,
    paste: Option<(String, u32, String)>,
    terminal_input: String,
    input_owner: Option<(String, u32)>,
    input_generation: u64,
}
#[derive(Clone, Debug)]
pub(crate) enum RemoteAction {
    Alias(String),
    Executable(String),
    Host(String),
    Connect,
    Disconnect,
    Query(String),
    Scope(ConversationId),
    All,
    Refresh,
    MoreCatalog,
    MoreSearch,
    Hit(Box<WorkspaceSearchHit>),
    CloseEvidence,
    ProjectRoot(String),
    ReviewProject,
    Preview(ConversationId, String),
    Continue(ConversationId, String),
    Detach,
    TerminalInput(String),
    TerminalKey(String, bool, bool, bool),
    TerminalEdit(String, u32, u64, String),
    TerminalSubmit(String, u32, u64),
    TerminalRows(String),
    TerminalCols(String),
    ResizeTerminal,
    CopyTerminal,
    ReviewPaste(String),
    ConfirmPaste,
    CancelPaste,
}
impl RemotePanel {
    pub(crate) fn initialize_dimensions(&mut self) {
        if self.terminal_rows.is_empty() {
            self.terminal_rows = "24".into();
        }
        if self.terminal_cols.is_empty() {
            self.terminal_cols = "80".into();
        }
    }

    pub(crate) fn poll(&mut self) {
        self.reader.poll();
        self.project.set_host(if self.open {
            self.reader.project_host()
        } else {
            None
        });
        self.project.poll();
        let input_owner = self
            .project
            .frame()
            .filter(|_| self.project.is_attached())
            .map(|frame| (frame.session.clone(), frame.epoch));
        if self.input_owner != input_owner {
            self.input_owner = input_owner;
            self.reset_terminal_draft();
            self.paste = None;
        }
        if let Some((epoch, revision)) = self.painted.lock().ok().and_then(|mut value| value.take())
        {
            if self.project.is_attached() {
                let _ = self.project.acknowledge(epoch, revision);
            }
        }
    }

    pub(crate) fn release_project(&mut self) {
        self.project.set_host(None);
        self.paste = None;
        self.clear_terminal_input();
        if let Ok(mut painted) = self.painted.lock() {
            *painted = None;
        }
    }

    fn clear_terminal_input(&mut self) {
        self.reset_terminal_draft();
        self.input_owner = None;
    }

    fn reset_terminal_draft(&mut self) {
        self.terminal_input.clear();
        self.input_generation = self.input_generation.wrapping_add(1);
    }

    fn input_owner_matches(&self, session: &str, epoch: u32) -> bool {
        self.project.is_writable()
            && self
                .input_owner
                .as_ref()
                .is_some_and(|owner| owner.0 == session && owner.1 == epoch)
            && self
                .project
                .frame()
                .is_some_and(|frame| frame.session == session && frame.epoch == epoch)
    }

    fn edit_terminal_input(
        &mut self,
        session: &str,
        epoch: u32,
        generation: u64,
        value: String,
    ) -> Result<(), String> {
        if generation != self.input_generation || !self.input_owner_matches(session, epoch) {
            return Err("Terminal input belongs to a retired view.".into());
        }
        let operations = terminal_edit_operations(&self.terminal_input, &value)?;
        for operation in operations {
            if let Err(error) = self.project.send(operation) {
                self.clear_terminal_input();
                return Err(error);
            }
        }
        self.terminal_input = value;
        Ok(())
    }

    pub(crate) fn visible_terminal_text(&self) -> String {
        self.project
            .frame()
            .map(|frame| {
                frame
                    .rows
                    .iter()
                    .map(|row| {
                        row.iter()
                            .filter(|cell| cell.width != 0)
                            .map(|cell| {
                                if cell.rendition & jterm_protocol::terminal::RENDITION_CONCEALED
                                    != 0
                                {
                                    " ".repeat(usize::from(cell.width))
                                } else {
                                    cell.text.clone()
                                }
                            })
                            .collect::<String>()
                            .trim_end_matches(' ')
                            .to_owned()
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }
}
impl Frost {
    pub(crate) fn workspace_remote_action(&mut self, generation: u64, action: RemoteAction) {
        let panel = &mut self.agent_sessions.remote;
        if !panel.open || panel.generation != generation {
            return;
        }
        match action {
            RemoteAction::Alias(value) if value.len() <= 1024 => panel.alias = value,
            RemoteAction::Executable(value) if value.len() <= 4096 => panel.executable = value,
            RemoteAction::Host(value) if value.len() <= 4096 => panel.host_id = value,
            RemoteAction::Connect => {
                panel.generation = panel.generation.wrapping_add(1);
                panel.target = format!("{} · {}", panel.alias.trim(), panel.host_id.trim());
                panel.query.clear();
                panel.release_project();
                panel
                    .reader
                    .connect(&panel.alias, &panel.executable, &panel.host_id);
            }
            RemoteAction::Disconnect => {
                panel.generation = panel.generation.wrapping_add(1);
                panel.release_project();
                panel.reader.disconnect();
                panel.query.clear();
                panel.target.clear();
            }
            RemoteAction::Query(value) if value.len() <= 8192 => {
                panel.query = value;
                panel
                    .reader
                    .set_search(&panel.query, panel.reader.conversation().cloned());
            }
            RemoteAction::Scope(id) => {
                if panel.reader.rows.iter().any(|row| row.id == id) {
                    panel.reader.set_search(&panel.query, Some(id));
                }
            }
            RemoteAction::All => {
                panel.query.clear();
                panel.reader.set_search("", None);
            }
            RemoteAction::Refresh => panel.reader.refresh(),
            RemoteAction::MoreCatalog => panel.reader.load_more_catalog(),
            RemoteAction::MoreSearch => panel.reader.load_more_search(),
            RemoteAction::Hit(hit) => panel.reader.open_hit(*hit),
            RemoteAction::CloseEvidence => panel.reader.clear_document(),
            RemoteAction::ProjectRoot(value) if value.len() <= 4096 => {
                panel.root = value;
                panel.paste = None;
                panel.clear_terminal_input();
                panel.project.invalidate();
                panel.notice = None;
                if let Ok(mut painted) = panel.painted.lock() {
                    *painted = None;
                }
            }
            RemoteAction::ReviewProject => {
                panel.notice = panel.project.review(&panel.root).err();
            }
            RemoteAction::Preview(id, revision) => {
                panel.notice = panel.project.preview(&id, &revision).err();
            }
            RemoteAction::Continue(id, revision) => {
                panel.notice = panel.project.attach(&id, &revision).err();
            }
            RemoteAction::Detach => {
                panel.paste = None;
                panel.clear_terminal_input();
                panel.project.detach();
            }
            RemoteAction::TerminalInput(value) if !value.is_empty() && value.len() <= 4096 => {
                panel.reset_terminal_draft();
                panel.notice = panel.project.send(Operation::Text { text: value }).err();
            }
            RemoteAction::TerminalKey(name, shift, alt, ctrl) => {
                panel.reset_terminal_draft();
                panel.notice = panel
                    .project
                    .send(Operation::Key {
                        name,
                        shift,
                        alt,
                        ctrl,
                    })
                    .err();
            }
            RemoteAction::TerminalEdit(session, epoch, generation, value) => {
                panel.notice = panel
                    .edit_terminal_input(&session, epoch, generation, value)
                    .err();
            }
            RemoteAction::TerminalSubmit(session, epoch, generation) => {
                if generation == panel.input_generation
                    && panel.input_owner_matches(&session, epoch)
                {
                    panel.notice = panel
                        .project
                        .send(Operation::Key {
                            name: "Enter".into(),
                            shift: false,
                            alt: false,
                            ctrl: false,
                        })
                        .err();
                    panel.reset_terminal_draft();
                }
            }
            RemoteAction::TerminalRows(value) if value.len() <= 3 => panel.terminal_rows = value,
            RemoteAction::TerminalCols(value) if value.len() <= 3 => panel.terminal_cols = value,
            RemoteAction::ResizeTerminal => {
                panel.notice = match (
                    if panel.terminal_rows.is_empty() {
                        Ok(24)
                    } else {
                        panel.terminal_rows.parse::<u16>()
                    },
                    if panel.terminal_cols.is_empty() {
                        Ok(80)
                    } else {
                        panel.terminal_cols.parse::<u16>()
                    },
                ) {
                    (Ok(rows), Ok(cols))
                        if (1..=120).contains(&rows) && (1..=256).contains(&cols) =>
                    {
                        panel.project.send(Operation::Resize { rows, cols }).err()
                    }
                    _ => Some("Choose 1–120 rows and 1–256 columns.".into()),
                };
            }
            RemoteAction::CopyTerminal => {}
            RemoteAction::ReviewPaste(value) if !value.is_empty() && value.len() <= 4096 => {
                panel.paste = panel
                    .project
                    .frame()
                    .filter(|_| panel.project.is_writable())
                    .map(|frame| (frame.session.clone(), frame.epoch, value));
            }
            RemoteAction::ConfirmPaste => {
                if let Some((session, epoch, text)) = panel.paste.take() {
                    if panel.project.is_writable()
                        && panel
                            .project
                            .frame()
                            .is_some_and(|frame| frame.session == session && frame.epoch == epoch)
                    {
                        panel.reset_terminal_draft();
                        panel.notice = panel.project.send(Operation::Paste { text }).err();
                    }
                }
            }
            RemoteAction::CancelPaste => panel.paste = None,
            _ => {
                panel.reader.notice =
                    Some("That input exceeds the limit. The previous value is retained.".into())
            }
        }
    }
    pub(crate) fn workspace_remote_view(&self) -> Element<'_, Message> {
        let size = self.chrome_font_size();
        let panel = &self.agent_sessions.remote;
        let reader = &panel.reader;
        let generation = panel.generation;
        let action = move |action| Message::WorkspaceRemoteAction(generation, action);
        let mut body = column![
            row![text("Remote Workspace").size(size + 2.0), Space::new().width(Length::Fill), button(text("Close").size(size)).on_press(Message::WorkspaceRemoteClose)].spacing(8).wrap(),
            text("Connect to an already running workspace host. SSH identity and protocol are checked before reading its catalog.").size(size),
            text("SSH config alias").size(size - 1.0),
            text_input("dev-host", &panel.alias).size(size).on_input(move |value| action(RemoteAction::Alias(value))),
            text("Absolute remote frontend executable").size(size - 1.0),
            text_input("/absolute/path/to/frontend", &panel.executable).size(size).on_input(move |value| action(RemoteAction::Executable(value))),
            text("Expected host ID").size(size - 1.0),
            text_input("Host identity", &panel.host_id).size(size).on_input(move |value| action(RemoteAction::Host(value))),
            text("Obtain the ID on that host with: frontend --jterm-workspace-host-id. Known-host verification and noninteractive SSH authentication remain enabled.").size(size - 1.0),
            row![button(text("Connect read-only").size(size)).on_press(action(RemoteAction::Connect)), button(text("Disconnect").size(size)).on_press(action(RemoteAction::Disconnect))].spacing(6).wrap(),
        ].spacing(8);
        if let Some(notice) = &reader.notice {
            body = body.push(text(notice).size(size));
        }
        if reader.loading || reader.search_loading || reader.document_loading {
            body = body.push(text("Reading remote host…").size(size));
        }
        if reader.connected {
            body = body
                .push(text(format!("Verified remote · {}", panel.target)).size(size + 1.0))
                .push(
                    text_input("Search remote saved evidence", &panel.query)
                        .size(size)
                        .on_input(move |value| action(RemoteAction::Query(value))),
                )
                .push(
                    row![
                        button(text("All remote sessions").size(size))
                            .on_press(action(RemoteAction::All)),
                        button(text("Refresh catalog").size(size)).on_press_maybe(
                            (!reader.loading).then(|| action(RemoteAction::Refresh))
                        )
                    ]
                    .spacing(6)
                    .wrap(),
                );
            if reader.searching() {
                for hit in &reader.page.hits {
                    body = body.push(
                        button(
                            column![
                                text(crate::review_text::visible_bounded(&hit.row.title, 100))
                                    .size(size),
                                text(hit.source.label()).size(size - 2.0),
                                text(crate::review_text::visible_bounded(&hit.snippet, 220))
                                    .size(size - 1.0),
                            ]
                            .spacing(3),
                        )
                        .on_press(action(RemoteAction::Hit(Box::new(hit.clone()))))
                        .width(Length::Fill)
                        .style(button::text),
                    );
                }
                body = body.push(text(reader.page.coverage.label()).size(size - 1.0));
                if reader.page.next_before.is_some() {
                    body = body.push(button(text("More evidence").size(size)).on_press_maybe(
                        (!reader.search_loading).then(|| action(RemoteAction::MoreSearch)),
                    ));
                }
            } else {
                body = body.push(
                    text(format!(
                        "{} of {} remote sessions loaded",
                        reader.rows.len(),
                        reader.total
                    ))
                    .size(size - 1.0),
                );
                for item in &reader.rows {
                    body = body.push(
                        button(
                            column![
                                text(crate::review_text::visible_bounded(&item.title, 100))
                                    .size(size),
                                text(format!(
                                    "{} · {}",
                                    item.provider,
                                    item.presentation().status_label
                                ))
                                .size(size - 1.0)
                            ]
                            .spacing(3),
                        )
                        .on_press(action(RemoteAction::Scope(item.id.clone())))
                        .width(Length::Fill)
                        .style(button::text),
                    );
                }
                if reader.next_before.is_some() {
                    body = body.push(button(text("More sessions").size(size)).on_press_maybe(
                        (!reader.loading).then(|| action(RemoteAction::MoreCatalog)),
                    ));
                }
            }
            if let Some(document) = &reader.document {
                body = body
                    .push(text("Remote saved evidence").size(size + 1.0))
                    .push(
                        text(format!(
                            "{} · {} · revision {}",
                            document.source.label(),
                            document.event_id,
                            document.revision
                        ))
                        .size(size - 1.0),
                    )
                    .push(
                        text(crate::review_text::visible_multiline_bounded(
                            &document.text,
                            256 * 1024,
                        ))
                        .size(size),
                    );
                if document.truncated {
                    body = body
                        .push(text("Retained excerpt; the source contains more.").size(size - 1.0));
                }
                body = body.push(
                    button(text("Close remote evidence").size(size))
                        .on_press(action(RemoteAction::CloseEvidence)),
                );
            }
        }
        if reader.connected {
            let project = &panel.project;
            let available = !project.is_busy() && !project.is_attached();
            body = body
                .push(text("Project working set").size(size + 2.0))
                .push(
                    text_input("Project root on connected host", &panel.root)
                        .size(size)
                        .on_input(move |value| action(RemoteAction::ProjectRoot(value))),
                )
                .push(
                    button(text("Review project").size(size)).on_press_maybe(
                        (available
                            && jterm_core::agent_workspace::normalize_project_working_set_root(
                                &panel.root,
                            )
                            .is_ok())
                        .then(|| action(RemoteAction::ReviewProject)),
                    ),
                );
            if let Some(notice) = panel.notice.as_deref().or_else(|| project.status()) {
                body = body.push(text(notice).size(size - 1.0));
            }
            if let Some(snapshot) = project.snapshot() {
                if snapshot.truncated {
                    body = body
                        .push(text("More project activity exists on the host.").size(size - 1.0));
                }
                for entry in &snapshot.entries {
                    let mut activity = column![
                        text(&entry.title).size(size),
                        text(format!(
                            "{} · {:?}",
                            if entry.kind == ConversationKind::Cli {
                                "Terminal"
                            } else {
                                "Task"
                            },
                            entry.state
                        ))
                        .size(size - 1.0)
                    ]
                    .spacing(3);
                    if let Some(directory) = entry.cwd.as_ref().or(entry.worktree.as_ref()) {
                        activity = activity.push(text(directory).size(size - 1.0));
                    }
                    if entry.kind == ConversationKind::Cli
                        && entry.state == ProjectWorkingSetState::Running
                    {
                        activity = activity.push(
                            row![
                                button(text("View terminal screen").size(size)).on_press_maybe(
                                    available.then(|| action(RemoteAction::Preview(
                                        entry.conversation.clone(),
                                        snapshot.revision.clone()
                                    )))
                                ),
                                button(text("Continue terminal here").size(size)).on_press_maybe(
                                    available.then(|| action(RemoteAction::Continue(
                                        entry.conversation.clone(),
                                        snapshot.revision.clone()
                                    )))
                                ),
                            ]
                            .spacing(6)
                            .wrap(),
                        );
                    }
                    body = body.push(container(activity).padding(8));
                }
            }
            if let Some(frame) = project.frame() {
                body = body
                    .push(text("Project terminal screen").size(size))
                    .push(
                        scrollable(
                            canvas::Canvas::new(ProjectCanvas {
                                frame,
                                generation,
                                writable: project.is_writable(),
                                painted: &panel.painted,
                            })
                            .width(frame.cols as f32 * 9.0)
                            .height(frame.rows.len() as f32 * 19.0),
                        )
                        .direction(scrollable::Direction::Both {
                            vertical: scrollable::Scrollbar::default(),
                            horizontal: scrollable::Scrollbar::default(),
                        })
                        .height(Length::Fixed((frame.rows.len() as f32 * 19.0).min(360.0))),
                    )
                    .push(
                        button(text("Copy visible terminal text").size(size))
                            .on_press(action(RemoteAction::CopyTerminal)),
                    );
                let session = frame.session.clone();
                let epoch = frame.epoch;
                let input_session = session.clone();
                let input_generation = panel.input_generation;
                let mut input = text_input("Terminal input", &panel.terminal_input).size(size);
                if project.is_writable() {
                    input = input
                        .on_input(move |value| {
                            action(RemoteAction::TerminalEdit(
                                input_session.clone(),
                                epoch,
                                input_generation,
                                value,
                            ))
                        })
                        .on_submit(action(RemoteAction::TerminalSubmit(
                            session,
                            epoch,
                            input_generation,
                        )))
                        .on_paste(move |value| action(RemoteAction::ReviewPaste(value)));
                }
                body = body.push(input);
                if let Some((_, _, pasted)) = &panel.paste {
                    body = body
                        .push(text("Review terminal paste").size(size))
                        .push(
                            text(jterm_core::review_input::safe_multiline_display(
                                pasted, 32768,
                            ))
                            .font(iced::Font::MONOSPACE)
                            .size(size - 1.0),
                        )
                        .push(
                            row![
                                button(text("Send reviewed paste").size(size)).on_press_maybe(
                                    project
                                        .is_writable()
                                        .then(|| action(RemoteAction::ConfirmPaste))
                                ),
                                button(text("Cancel paste").size(size))
                                    .on_press(action(RemoteAction::CancelPaste))
                            ]
                            .spacing(6),
                        );
                }
            }
            body = body.push(
                row![
                    button(text("Detach terminal").size(size)).on_press_maybe(
                        project.is_attached().then(|| action(RemoteAction::Detach))
                    ),
                    text_input(
                        "Terminal rows",
                        if panel.terminal_rows.is_empty() {
                            "24"
                        } else {
                            &panel.terminal_rows
                        }
                    )
                    .width(70)
                    .on_input(move |value| action(RemoteAction::TerminalRows(value))),
                    text_input(
                        "Terminal columns",
                        if panel.terminal_cols.is_empty() {
                            "80"
                        } else {
                            &panel.terminal_cols
                        }
                    )
                    .width(80)
                    .on_input(move |value| action(RemoteAction::TerminalCols(value))),
                    button(text("Apply terminal size").size(size)).on_press_maybe(
                        project
                            .is_writable()
                            .then(|| action(RemoteAction::ResizeTerminal))
                    ),
                ]
                .spacing(6)
                .wrap(),
            );
        }
        let panel = container(scrollable(body).height(Length::Fill))
            .padding(12)
            .width((self.win_size.width - 24.0).clamp(220.0, 740.0))
            .height((self.win_size.height - 36.0).clamp(180.0, 760.0))
            .style(self.popup_style());
        let background = mouse_area(
            container(Space::new())
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .on_press(Message::WorkspaceRemoteClose);
        let centered = container(opaque(panel))
            .center_x(Length::Fill)
            .center_y(Length::Fill);
        crate::widget_identity_scope::scope_key(
            ("remote-workspace", generation),
            stack![background, centered],
        )
    }
}

struct ProjectCanvas<'a> {
    frame: &'a WireFrame,
    generation: u64,
    writable: bool,
    painted: &'a Arc<Mutex<Option<(u32, u32)>>>,
}

impl canvas::Program<Message> for ProjectCanvas<'_> {
    type State = bool;

    fn update(
        &self,
        focused: &mut bool,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: iced::mouse::Cursor,
    ) -> Option<iced::widget::Action<Message>> {
        if matches!(
            event,
            iced::Event::Mouse(iced::mouse::Event::ButtonPressed(_))
        ) {
            *focused = self.writable && cursor.is_over(bounds);
        }
        if !*focused || !self.writable {
            return None;
        }
        let iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key,
            modifiers,
            text,
            ..
        }) = event
        else {
            return None;
        };
        let input = match key {
            iced::keyboard::Key::Named(named) => {
                use iced::keyboard::key::Named;
                let name = match named {
                    Named::Enter => "Enter",
                    Named::Backspace => "Backspace",
                    Named::Tab => "Tab",
                    Named::ArrowUp => "ArrowUp",
                    Named::ArrowDown => "ArrowDown",
                    Named::ArrowLeft => "ArrowLeft",
                    Named::ArrowRight => "ArrowRight",
                    Named::Home => "Home",
                    Named::End => "End",
                    Named::PageUp => "PageUp",
                    Named::PageDown => "PageDown",
                    Named::Delete => "Delete",
                    Named::Insert => "Insert",
                    Named::F1 => "F1",
                    Named::F2 => "F2",
                    Named::F3 => "F3",
                    Named::F4 => "F4",
                    Named::F5 => "F5",
                    Named::F6 => "F6",
                    Named::F7 => "F7",
                    Named::F8 => "F8",
                    Named::F9 => "F9",
                    Named::F10 => "F10",
                    Named::F11 => "F11",
                    Named::F12 => "F12",
                    _ => return None,
                };
                RemoteAction::TerminalKey(
                    name.into(),
                    modifiers.shift(),
                    modifiers.alt(),
                    modifiers.control(),
                )
            }
            iced::keyboard::Key::Character(value) if modifiers.control() || modifiers.alt() => {
                RemoteAction::TerminalKey(
                    value.to_string(),
                    modifiers.shift(),
                    modifiers.alt(),
                    modifiers.control(),
                )
            }
            _ => {
                let value = text.as_ref()?;
                if value.is_empty() || value.len() > 4096 || modifiers.logo() {
                    return None;
                }
                RemoteAction::TerminalInput(value.to_string())
            }
        };
        Some(
            iced::widget::Action::publish(Message::WorkspaceRemoteAction(self.generation, input))
                .and_capture(),
        )
    }

    fn draw(
        &self,
        _: &bool,
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut canvas = canvas::Frame::new(renderer, bounds.size());
        for (row_index, row) in self.frame.rows.iter().enumerate() {
            for (column, cell) in row.iter().enumerate() {
                canvas.fill_rectangle(
                    Point::new(column as f32 * 9.0, row_index as f32 * 19.0),
                    Size::new(9.0, 19.0),
                    wire_color(&cell.background),
                );
            }
            for (column, cell) in row.iter().enumerate().filter(|(_, cell)| cell.width != 0) {
                if cell.rendition & jterm_protocol::terminal::RENDITION_CONCEALED != 0 {
                    continue;
                }
                let position = Point::new(column as f32 * 9.0, row_index as f32 * 19.0);
                let width = 9.0 * f32::from(cell.width);
                let mut foreground = wire_color(&cell.foreground);
                if cell.style & 16 != 0 {
                    foreground.a *= 0.6;
                }
                let font = iced::Font {
                    weight: if cell.style & 1 != 0 {
                        iced::font::Weight::Bold
                    } else {
                        iced::font::Weight::Normal
                    },
                    style: if cell.style & 2 != 0 {
                        iced::font::Style::Italic
                    } else {
                        iced::font::Style::Normal
                    },
                    ..iced::Font::MONOSPACE
                };
                canvas.with_clip(Rectangle::new(position, Size::new(width, 19.0)), |paint| {
                    paint.fill_text(canvas::Text {
                        content: cell.text.clone(),
                        position,
                        color: foreground,
                        size: 14.0.into(),
                        font,
                        shaping: iced::advanced::text::Shaping::Advanced,
                        ..canvas::Text::default()
                    });
                });
                for (enabled, offset) in [
                    (cell.style & 4 != 0, 17.0),
                    (cell.style & 8 != 0, 9.0),
                    (
                        cell.rendition & jterm_protocol::terminal::RENDITION_OVERLINE != 0,
                        1.0,
                    ),
                ] {
                    if enabled {
                        canvas.fill_rectangle(
                            Point::new(position.x, position.y + offset),
                            Size::new(width, 1.0),
                            foreground,
                        );
                    }
                }
            }
        }
        if self.frame.cursor_visible {
            let x = self.frame.cursor_col as f32 * 9.0;
            let y = self.frame.cursor_row as f32 * 19.0;
            let shape = match self.frame.cursor_shape {
                jterm_protocol::terminal::CursorShape::Beam => {
                    (Point::new(x, y), Size::new(2.0, 19.0))
                }
                jterm_protocol::terminal::CursorShape::Underline => {
                    (Point::new(x, y + 17.0), Size::new(9.0, 2.0))
                }
                _ => (Point::new(x, y), Size::new(9.0, 19.0)),
            };
            let cursor = self.frame.cursor_color.map_or(
                Color::from_rgba(0.8, 0.85, 0.9, 0.4),
                |jterm_protocol::terminal::RgbColor(r, g, b)| Color {
                    a: 0.4,
                    ..Color::from_rgb8(r, g, b)
                },
            );
            canvas.fill_rectangle(shape.0, shape.1, cursor);
        }
        if let Ok(mut painted) = self.painted.lock() {
            *painted = Some((self.frame.epoch, self.frame.revision));
        }
        vec![canvas.into_geometry()]
    }
}

fn wire_color(value: &str) -> Color {
    let component = |range: std::ops::Range<usize>| {
        value
            .get(range)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            .unwrap_or(0)
    };
    Color::from_rgb8(component(1..3), component(3..5), component(5..7))
}

fn terminal_edit_operations(previous: &str, value: &str) -> Result<Vec<Operation>, String> {
    if value.len() > 4096 || value.chars().any(char::is_control) {
        return Err(
            "Terminal input must fit within 4096 UTF-8 bytes and contain ordinary text.".into(),
        );
    }
    if let Some(suffix) = value.strip_prefix(previous) {
        return Ok(if suffix.is_empty() {
            Vec::new()
        } else {
            vec![Operation::Text {
                text: suffix.into(),
            }]
        });
    }
    let old = text_input::Value::new(previous);
    let new = text_input::Value::new(value);
    let mut common = 0;
    while common < old.len().min(new.len())
        && old.select(common, common + 1).to_string() == new.select(common, common + 1).to_string()
    {
        common += 1;
    }
    let removed = old.len() - common;
    if removed > 16 {
        return Err("Edit a shorter terminal input suffix at a time.".into());
    }
    let mut operations = (0..removed)
        .map(|_| Operation::Key {
            name: "Backspace".into(),
            shift: false,
            alt: false,
            ctrl: false,
        })
        .collect::<Vec<_>>();
    let suffix = new.select(common, new.len()).to_string();
    if !suffix.is_empty() {
        operations.push(Operation::Text { text: suffix });
    }
    Ok(operations)
}

#[cfg(test)]
mod project_input_tests {
    use super::*;

    #[test]
    fn cumulative_iced_edits_send_each_new_character_once() {
        let mut old = String::new();
        let mut writes = String::new();
        for value in [
            "f", "fr", "fro", "fros", "frost", "frost", "frost-", "frost-1",
        ] {
            for operation in terminal_edit_operations(&old, value).unwrap() {
                match operation {
                    Operation::Text { text } => writes.push_str(&text),
                    _ => panic!("unexpected key"),
                }
            }
            old = value.into();
        }
        assert_eq!(writes, "frost-1");
    }

    #[test]
    fn terminal_edits_preserve_grapheme_boundaries_and_bound_rewrites() {
        let operations = terminal_edit_operations("a界e\u{301}", "a界").unwrap();
        assert!(
            matches!(operations.as_slice(), [Operation::Key { name, .. }] if name == "Backspace")
        );
        let operations = terminal_edit_operations("abc", "axbc").unwrap();
        assert!(matches!(&operations[0], Operation::Key { name, .. } if name == "Backspace"));
        assert!(matches!(&operations[1], Operation::Key { name, .. } if name == "Backspace"));
        assert!(matches!(&operations[2], Operation::Text { text } if text == "xbc"));
        assert!(terminal_edit_operations(&"x".repeat(17), "").is_err());
        assert!(terminal_edit_operations("", "x\n").is_err());
        assert!(terminal_edit_operations("", &"界".repeat(1366)).is_err());
    }
}
