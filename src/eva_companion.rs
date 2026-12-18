//! One window-owned shared Eva. No automatic terminal reads or direct model/audio calls.
//! Only an explicitly previewed and approved selection may join a dialogue request.
//! NativePresented means successful native submission, NOT GPU completion/scanout.
use crate::eva_native_trace::{self as native_trace, Metric, Motion};
use crate::eva_task_attention::{self as task_attention, Item as AttentionItem};
use crate::{Frost, Message};
#[path = "eva_x11_owner.rs"]
mod x11_owner;
use companion_host::{self as shared, atlas, expressions::BodyGrid, Placement, Rect, Request};
use iced::widget::{
    button, canvas, checkbox, column, container, pick_list, row, scrollable, text, text_editor,
    text_input,
};
use iced::{Color, Element, Length, Point, Rectangle};
use jterm_core::agent_workspace::WorkspacePresentation;
use shared::{
    conversation_switch::ProjectConversationSwitch,
    plan_draft::PlanDraft,
    provider::{CloudMode, ModelRole},
    work_card::{self, ConversationTransferView, DialogueState, DialogueStatus, ReplyPart},
};
use std::hash::{Hash, Hasher};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
#[path = "eva_wayland_owner.rs"]
mod wayland_owner;

#[path = "eva_plans.rs"]
pub(crate) mod plans;

type DraftScope = (String, Option<String>, Option<String>);
pub(crate) const REPLY_READER_ID: &str = "eva-reply-reader";
pub(crate) const COMPOSER_ID: &str = "eva-composer";
pub(crate) const CARD_SCROLL_ID: &str = "eva-card-scroll";
const CONTEXT_EXCERPT_BYTES: usize = 4096;
const FAILED_OUTPUT_SOURCE: &str = "failed-output";

fn is_failed_output(source: &str) -> bool {
    source
        .strip_prefix(FAILED_OUTPUT_SOURCE)
        .is_some_and(|suffix| suffix.starts_with('-'))
}

fn draft_scope(context: &shared::ContextRef) -> DraftScope {
    (
        context.pane_id.clone(),
        context.task_id.clone(),
        context.project_id.clone(),
    )
}

fn navigation_slot(width: f32, height: f32) -> Option<(f32, f32)> {
    if !width.is_finite() || !height.is_finite() {
        return None;
    }
    // Leave navigation controls and its scrolling list their own space.
    let available = (width - 24., height - 260.);
    if available.0 >= 240. && available.1 >= 242. {
        Some((240., 242.))
    } else if available.0 >= 120. && available.1 >= 121. {
        Some((120., 121.))
    } else if available.0 >= MINI_SLOT.0 && available.1 >= MINI_SLOT.1 {
        Some(MINI_SLOT)
    } else {
        None
    }
}

const MINI_SLOT: (f32, f32) = (88., 62.);

fn navigation_grid(size: Option<(f32, f32)>) -> BodyGrid {
    match size {
        Some(s) if s == MINI_SLOT => BodyGrid::Mini,
        Some((w, h)) if w < 240. || h < 242. => BodyGrid::Compact,
        _ => BodyGrid::Full,
    }
}

fn companion_button<'a>(label: iced::widget::Text<'a>) -> iced::widget::Button<'a, Message> {
    button(label.size(11))
        .padding([5, 8])
        .style(crate::native_shell::header_outlined_style())
}

fn eva_reply_body<'a>(eva: &Eva, turn: &str, reply: &str) -> Element<'a, Message> {
    let mut body = column![].spacing(5);
    for (index, part) in work_card::reply_parts(reply).into_iter().enumerate() {
        match part {
            ReplyPart::Text(value) => {
                body = body.push(
                    text(value.to_owned())
                        .size(12)
                        .wrapping(text::Wrapping::WordOrGlyph),
                );
            }
            ReplyPart::Code(code) => {
                let key = (turn.to_owned(), index);
                let expandable = code.lines().count() > 8;
                let expanded = eva.expanded_code.contains(&key);
                let mut controls = row![companion_button(text("Copy code"))
                    .on_press(Message::Eva(Event::ReplyCodeCopy(key.0.clone(), key.1),)),]
                .spacing(5);
                if expandable {
                    controls = controls.push(
                        companion_button(text(if expanded {
                            "Collapse code"
                        } else {
                            "Expand code"
                        }))
                        .on_press(Message::Eva(Event::ReplyCodeToggle(key.0, key.1))),
                    );
                }
                body = body.push(controls.wrap());
                if !expandable || expanded {
                    body = body.push(
                        text(code.to_owned())
                            .font(iced::Font::MONOSPACE)
                            .size(11)
                            .wrapping(text::Wrapping::WordOrGlyph),
                    );
                }
            }
        }
    }
    body.into()
}

#[derive(Clone, Debug)]
pub(crate) enum Event {
    Wake,
    #[cfg(target_os = "linux")]
    WaylandOwnerRegistration(u64, wayland_owner::Outcome),
    ToggleDetails,
    OwnerDiagnosticsToggle,
    LocatePreviousOwner,
    CloseCard,
    Express(shared::expressions::Expression),
    EndExpression,
    ExpressionEscape,
    ExpressionTick,
    ForceClose(u64),
    KeepOpen(u64),
    Geometry(Rectangle),
    FollowMouse(bool),
    Pointer(Option<Point>),
    PreviewPose(String),
    PreviewMood(String),
    Bind(iced::window::Id),
    Animate(u64),
    InputIdle(u64),
    Skin(String),
    Enabled(bool),
    Contrast(bool),
    Intent(Intent),
    Quiet(bool),
    Night(bool),
    InputFocus(bool),
    DraftAction(text_editor::Action, u64),
    EditAndResend(String, u64, String),
    Submit(u64),
    CancelDialogue(String),
    ReplySeen(String),
    ReplyLatest,
    ReplyCodeToggle(String, usize),
    ReplyCodeCopy(String, usize),
    NoticeSeen(String),
    NoticeDismiss(String),
    ProposalApprove(String),
    ProposalDecline(String),
    Plans(plans::Event, shared::ContextRef),
    PlanCopy(plans::CopyKind, shared::ContextRef),
    WatchTask,
    GoalStop(String),
    DialogueSave(String, u64),
    HistoryScope(String),
    HistorySourcesToggle(String, u64),
    HistoryLoad(bool, u64),
    VoiceTextReview(u64),
    VoiceTextForget(u64),
    ConversationControl(shared::ConversationAction, u64),
    ProjectConversationReturn(u64),
    ProjectConversationStart(u64),
    ConversationTransferToggle,
    ConversationTransferExport(u64),
    ConversationTransferRevoke(u64),
    ConversationTransferInput(String),
    ConversationTransferImport(u64),
    ModelRole(ModelRole),
    ProviderToggle,
    ProviderMode(CloudMode),
    ProviderCheck(bool),
    MemoryRetrievalToggle(shared::MemoryScope, bool, u64),
    MemoryRetrievalPause(u64),
    AttentionToggle,
    AttentionReview(AttentionItem, u64),
    AttentionOpenTask(AttentionItem, u64),
    ProactivityToggle,
    ProactivityControl(shared::ProactivityAction, u64),
    SelectionCapture(u64, bool),
    SelectionReview(u64, String),
    SelectionApprove(String, u64, bool),
    SelectionCancel,
    WorkspaceQuestion(String, String),
    WorkspaceSend(String),
    WorkspaceCancel(String),
    ProjectDraft(String),
    ProjectAssign(u64),
    MemoryProject(bool),
    ScopeDiscover(Option<String>),
    StoredScopeDiscover(Option<String>),
    ScopeReview(shared::MemoryScope, u64),
    ScopeApprove(String, String, u64),
    ScopeCurrent,
    ArchiveDraft(String),
    ArchiveProject(bool),
    MemoryList,
    MemoryMore,
    MemoryReportSource(i64, u64, u64),
    MemoryGlobal(bool),
    MemoryKey(String),
    MemoryValue(String),
    MemoryKind(String),
    MemorySave(u64),
    MemoryConfidence(String),
    MemoryHalfLife(String),
    MemoryAssess(i64, u64, u64),
    MemoryDelete(i64, u64, u64),
    MemoryClear(u64),
    MemoryApprove(u64, String, u64),
    MemoryCancel,
    MemoryPause(bool),
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Intent {
    Follow,
    Stay,
    Hide,
    Recall,
}
#[derive(Clone)]
struct Wake {
    id: u64,
    signal: tokio::sync::watch::Sender<u64>,
}
impl Hash for Wake {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.id.hash(h)
    }
}
impl PartialEq for Wake {
    fn eq(&self, o: &Self) -> bool {
        self.id == o.id
    }
}
impl Eq for Wake {}
#[derive(Default)]
struct Submission {
    /// Written only while drawing a body-free root tree, never by message receipt.
    cleared_tree: AtomicU64,
    after: AtomicU64,
    pending: AtomicBool,
    submitted: AtomicU64,
    body_tree: AtomicU64,
    body_after: AtomicU64,
    body_pending: AtomicBool,
    body_submitted: AtomicU64,
    trace: native_trace::Trace,
}
impl Submission {
    fn begin_draw(&self) {
        self.cleared_tree.store(0, Ordering::Release);
        self.body_tree.store(0, Ordering::Release);
        self.trace.begin_draw();
    }
    fn snapshot(&self) -> (u64, u64) {
        (
            self.cleared_tree.load(Ordering::Acquire),
            self.body_tree.load(Ordering::Acquire),
        )
    }
    fn needs_feedback(&self) -> bool {
        (self.pending.load(Ordering::Acquire)
            && self.cleared_tree.load(Ordering::Acquire) > self.after.load(Ordering::Acquire))
            || (self.body_pending.load(Ordering::Acquire)
                && self.body_tree.load(Ordering::Acquire) > self.body_after.load(Ordering::Acquire))
    }
    fn presented_snapshot(&self, (serial, body): (u64, u64)) -> bool {
        let retired = serial > self.after.load(Ordering::Acquire)
            && self.pending.swap(false, Ordering::AcqRel);
        if retired {
            self.submitted.store(serial, Ordering::Release);
        }
        let appeared = body > self.body_after.load(Ordering::Acquire)
            && self.body_pending.swap(false, Ordering::AcqRel);
        if appeared {
            self.body_submitted.store(body, Ordering::Release);
        }
        retired || appeared
    }
    #[cfg(test)]
    fn presented(&self) -> bool {
        self.presented_snapshot(self.snapshot())
    }
}
fn task_reference(host: &str, pane: usize, task: u64) -> String {
    format!("{host}:pane-{pane}:task-{task}")
}
fn review_matches(
    current: Option<&shared::ContextRef>,
    pending: &(shared::ContextRef, shared::MemoryReview),
    id: u64,
    digest: &str,
    revision: u64,
) -> bool {
    current == Some(&pending.0)
        && pending.0.revision == revision
        && pending.1.id == id
        && pending.1.digest == digest
}
fn scope_approval_matches(
    current: Option<&shared::ContextRef>,
    pending: &(shared::ContextRef, shared::MemoryScope, String, String),
    id: &str,
    digest: &str,
    revision: u64,
) -> bool {
    current == Some(&pending.0)
        && pending.0.revision == revision
        && pending.2 == id
        && pending.3 == digest
}
fn selection_matches(
    current: Option<&shared::ContextRef>,
    preview: &(shared::ContextRef, String, String),
    evidence: &shared::SelectionEvidence,
) -> bool {
    current == Some(&evidence.context)
        && preview.0 == evidence.context
        && preview.1 == evidence.text
        && preview.2 == evidence.source_event_id
}
pub(crate) struct Eva {
    x11_owner: Option<x11_owner::Owner>,
    pub(crate) host: shared::SharedHost,
    wake: Wake,
    submission: Arc<Submission>,
    registration: Option<iced_winit::presentation_observer::Registration>,
    retirement_armed: Option<(shared::Token, u64)>,
    generation: u64,
    admission_generation: u64,
    drawn_token: Option<shared::Token>,
    action_started: Instant,
    last_pose: Option<(atlas::Pose, Option<shared::TaskStatus>)>,
    comfort: (bool, bool),
    body: shared::expressions::LiveBody,
    cache: canvas::Cache,
    placement: Placement,
    mouse_follow: shared::mouse_follow::MouseFollow,
    walking: Option<Rect>,
    geometry: Option<Rect>,
    slot_size: Option<(f32, f32)>,
    metadata: Option<(bool, bool, bool, bool, Rect)>,
    input_until: Option<Instant>,
    input_generation: u64,
    deadline: Option<(u64, Instant)>,
    animation_generation: u64,
    closed: bool,
    pub closing: bool,
    close_guarded: bool,
    close_paused_for_work: bool,
    close_ui_revision: u64,
    cancel_key: shared::CancelKeyLease,
    force_close: bool,
    terminal_work_confirmed: bool,
    task_revision: u64,
    running_task: Option<(usize, bool)>,
    task_ids: std::collections::BTreeMap<usize, u64>,
    task_active: std::collections::BTreeSet<usize>,
    pub(crate) context: Option<shared::ContextRef>,
    context_revision: u64,
    #[cfg(not(feature = "eva-handoff-recovery"))]
    task_projects: std::collections::HashMap<jterm_core::agent_task::TaskId, String>,
    attention_open: bool,
    attention_first: bool,
    attention_review: Option<AttentionItem>,
    proactivity_open: bool,
    expression: Option<(shared::expressions::Playback, Instant)>,
    input_focused: bool,
    details_open: bool,
    #[cfg(target_os = "linux")]
    wayland_owner: wayland_owner::Registration,
    owner_diagnostics_open: bool,
    draft: text_editor::Content,
    retry_draft: bool,
    scoped_drafts: std::collections::BTreeMap<DraftScope, String>,
    dialogue: Option<(String, shared::ContextRef)>,
    dialogue_save: shared::DialogueSave,
    /// Local request error, shown until the history view changes.
    history_error: Option<(String, u64)>,
    /// Rendered page text keyed by view revision; view() stays allocation-free.
    history_text: (u64, String),
    /// Local voice-text request error, shown until the status changes.
    voice_text_error: Option<(String, u64)>,
    pub(crate) dialogue_status: DialogueStatus,
    work_card_withdrawal: u64,
    conversation_requested: Option<shared::ContextRef>,
    conversation_id: Option<String>,
    project_switch: ProjectConversationSwitch,
    plans: plans::Plans,
    conversation_paused: bool,
    conversation_selection_pending: bool,
    conversation_selection_turn: Option<String>,
    conversation_selection_until: Option<Instant>,
    conversation_history: Option<(usize, Vec<shared::HistorySource>, Vec<String>)>,
    conversation_history_expanded: bool,
    memory_retrieval: Vec<shared::MemoryScope>,
    memory_retrieval_until: Option<Instant>,
    conversation_transfer: ConversationTransferView,
    conversation_transfer_open: bool,
    provider_inspected: Option<u64>,
    provider_open: bool,
    provider_notice: Option<&'static str>,
    model_role: ModelRole,
    dialogue_reply: String,
    earlier_replies: std::collections::VecDeque<(String, String)>,
    dialogue_has_private_source: bool,
    expanded_code: std::collections::HashSet<(String, usize)>,
    projects: std::collections::BTreeMap<String, String>,
    project_draft: String,
    memory_project: bool,
    pub(crate) workspace_source: Option<crate::eva_workspace_materials::Proof>,
    workspace_review: Option<shared::workspace_review::Review>,
    pub(crate) workspace_generation: u64,
    pub(crate) workspace_checking: bool,
    workspace_question: String,
    workspace_turn: Option<String>,
    workspace_text: String,
    workspace_notice: Option<String>,
    selection_captured_at: u64,
    selection_preview: Option<(shared::ContextRef, String, String)>,
    selection_review: Option<shared::SelectionEvidence>,
    selection_once: bool,
    selection_approved: Option<shared::SelectionEvidence>,
    conversation_source: Option<shared::SelectionEvidence>,
    stored_scopes: Vec<shared::MemoryScope>,
    stored_scope_next: Option<String>,
    task_scopes: Vec<shared::TaskScopeInfo>,
    scope_next: Option<String>,
    scope_review: Option<(shared::ContextRef, shared::MemoryScope, String, String)>,
    managed_scope: Option<shared::MemoryScope>,
    archive_draft: String,
    archive_project: bool,
    memory_global: bool,
    memory_key: String,
    memory_value: String,
    memory_confidence: String,
    memory_half_life_days: String,
    memory_context: Option<shared::ContextRef>,
    memory_entries: Vec<shared::MemoryManagementEntry>,
    memory_review: Option<(shared::ContextRef, shared::MemoryReview)>,
    memory_kind: shared::MemoryManagementKind,
    memory_review_kind: Option<shared::MemoryManagementKind>,
    memory_typed_pending: Option<(
        shared::ContextRef,
        shared::MemoryChange,
        shared::MemoryManagementKind,
    )>,
    memory_status: String,
    memory_paused: bool,
    memory_next: Option<i64>,
    memory_append: bool,
}
impl Eva {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let (signal, _) = tokio::sync::watch::channel(0u64);
        let wake = Wake {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            signal,
        };
        let tx = wake.signal.clone();
        // Frost can open its own task composer for an approved handoff.
        let (host, x11_owner) = if x11_owner::requested() {
            let (host, startup) = shared::SharedHost::from_env_delegating_pending_x11(
                "frost",
                shared::RetirementCapability::NativePresented,
                move || {
                    tx.send_modify(|n| *n = n.wrapping_add(1));
                },
            );
            (host, Some(x11_owner::Owner::new(startup)))
        } else {
            (
                shared::SharedHost::from_env_delegating(
                    "frost",
                    shared::RetirementCapability::NativePresented,
                    move || {
                        tx.send_modify(|n| *n = n.wrapping_add(1));
                    },
                ),
                None,
            )
        };
        Self {
            x11_owner,
            host,
            wake,
            submission: Arc::new(Submission::default()),
            registration: None,
            retirement_armed: None,
            generation: 1,
            admission_generation: 0,
            drawn_token: None,
            action_started: Instant::now(),
            last_pose: None,
            comfort: (false, false),
            body: Default::default(),
            cache: canvas::Cache::new(),
            placement: Placement::Hidden,
            mouse_follow: Default::default(),
            walking: None,
            geometry: None,
            slot_size: None,
            metadata: None,
            input_until: None,
            input_generation: 0,
            deadline: None,
            animation_generation: 0,
            closed: false,
            closing: false,
            close_guarded: false,
            close_paused_for_work: false,
            close_ui_revision: 0,
            cancel_key: Default::default(),
            force_close: false,
            terminal_work_confirmed: false,
            task_revision: 0,
            running_task: None,
            task_ids: Default::default(),
            task_active: Default::default(),
            context: None,
            context_revision: 0,
            expression: None,
            input_focused: false,
            details_open: false,
            #[cfg(target_os = "linux")]
            wayland_owner: Default::default(),
            owner_diagnostics_open: false,
            draft: Default::default(),
            retry_draft: false,
            scoped_drafts: Default::default(),
            dialogue: None,
            dialogue_save: Default::default(),
            history_error: None,
            history_text: (0, String::new()),
            voice_text_error: None,
            dialogue_status: DialogueStatus::READY,
            work_card_withdrawal: 0,
            conversation_requested: None,
            conversation_id: None,
            project_switch: Default::default(),
            plans: Default::default(),
            #[cfg(not(feature = "eva-handoff-recovery"))]
            task_projects: Default::default(),
            attention_open: false,
            attention_first: false,
            attention_review: None,
            proactivity_open: false,
            conversation_paused: false,
            conversation_selection_pending: false,
            conversation_selection_turn: None,
            conversation_selection_until: None,
            conversation_history: None,
            conversation_history_expanded: false,
            memory_retrieval: Vec::new(),
            memory_retrieval_until: None,
            conversation_transfer: Default::default(),
            conversation_transfer_open: false,
            provider_inspected: None,
            provider_open: false,
            provider_notice: None,
            model_role: ModelRole::Work,
            dialogue_reply: String::new(),
            earlier_replies: Default::default(),
            dialogue_has_private_source: false,
            expanded_code: Default::default(),
            projects: Default::default(),
            project_draft: String::new(),
            memory_project: false,
            workspace_source: None,
            workspace_review: None,
            workspace_generation: 0,
            workspace_checking: false,
            workspace_question: String::new(),
            workspace_turn: None,
            workspace_text: String::new(),
            workspace_notice: None,
            selection_captured_at: 0,
            selection_preview: None,
            selection_review: None,
            selection_once: false,
            selection_approved: None,
            conversation_source: None,
            stored_scopes: vec![],
            stored_scope_next: None,
            task_scopes: vec![],
            scope_next: None,
            scope_review: None,
            managed_scope: None,
            archive_draft: String::new(),
            archive_project: false,
            memory_global: false,
            memory_key: String::new(),
            memory_value: String::new(),
            memory_confidence: String::new(),
            memory_half_life_days: String::new(),
            memory_context: None,
            memory_entries: vec![],
            memory_review: None,
            memory_kind: shared::MemoryManagementKind::Note,
            memory_review_kind: None,
            memory_typed_pending: None,
            memory_status: "No memory write receipt".into(),
            memory_paused: false,
            memory_next: None,
            memory_append: false,
        }
    }
    pub fn bind(&mut self, id: iced::window::Id) {
        if self.registration.is_some() || self.closed {
            return;
        }
        let submission = self.submission.clone();
        let signal = self.wake.signal.clone();
        let before = self.submission.clone();
        let capture = self.submission.clone();
        self.registration = Some(iced_winit::presentation_observer::register_with_receipt(
            id,
            move || before.begin_draw(),
            move || {
                let host = capture.needs_feedback().then(|| capture.snapshot());
                let trace = capture.trace.capture();
                (host.is_some() || trace.is_some()).then_some((host, trace))
            },
            move |native_serial, (host, trace)| {
                if let Some(snapshot) = host {
                    let accepted = submission.presented_snapshot(snapshot);
                    log::debug!(target: "eva_native_host", "native host receipt native_pass={native_serial} cleared_frame={} body_frame={} accepted={accepted}", snapshot.0, snapshot.1);
                    if accepted {
                        signal.send_modify(|n| *n = n.wrapping_add(1));
                    }
                }
                if let Some(trace) = trace {
                    submission.trace.presented(native_serial, trace);
                }
            },
        ));
    }
    pub fn input(&mut self) {
        self.input_generation = self.input_generation.wrapping_add(1);
        self.input_until = Some(Instant::now() + Duration::from_millis(900));
    }
    fn advance(&mut self) -> bool {
        self.host.begin_frame(self.generation);
        let submitted = self.submission.submitted.swap(0, Ordering::AcqRel);
        if submitted != 0 {
            self.host.frame_presented(submitted);
        }
        let body = self.submission.body_submitted.swap(0, Ordering::AcqRel);
        if body != 0 {
            self.host.body_submitted(body);
            self.host.frame_presented(body);
        }
        let received = self.host.poll();
        if self.owner_diagnostics_open && self.host.owner_diagnostics().is_none() {
            self.owner_diagnostics_open = false;
        }
        let comfort = (self.host.gate.quiet(), self.host.gate.night());
        if comfort != self.comfort {
            self.comfort = comfort;
            self.cache.clear();
            self.deadline = None;
        }
        if self.host.gate.token() != self.drawn_token.as_ref() {
            self.drawn_token = self.host.gate.token().cloned();
            self.action_started = Instant::now();
            self.last_pose = None;
            self.submission
                .body_after
                .store(self.generation, Ordering::Release);
            self.submission
                .body_pending
                .store(self.drawn_token.is_some(), Ordering::Release);
        }
        let connection = self.host.gate.admission_generation();
        if connection != self.admission_generation {
            self.admission_generation = connection;
            self.metadata = None;
            self.running_task = None;
            self.project_switch.clear();
            self.clear_consents();
            self.switch_draft(None);
            self.context = None;
            self.conversation_requested = None;
            self.memory_review = None;
            self.memory_typed_pending = None;
            self.memory_review_kind = None;
            self.retirement_armed = None;
            if self.closing {
                self.send(Request::Withdraw);
            }
        }
        let withdrawal = self.host.work_card_withdrawal_generation();
        if self.work_card_withdrawal != withdrawal {
            self.work_card_withdrawal = withdrawal;
            self.project_switch.clear();
            self.project_switch.observe_context(self.context.as_ref());
            self.clear_consents();
            self.model_role = ModelRole::Work;
        }
        if self.details_open
            && self.host.gate.provider_controls_supported()
            && self.host.gate.admits_work_card()
            && self.provider_inspected != Some(self.host.gate.admission_generation())
        {
            self.provider_inspected = Some(self.host.gate.admission_generation());
            self.host.inspect_provider();
        }
        if self.host.provider_card.view().is_none_or(|view| {
            view.mode == CloudMode::Local
                || !view
                    .models
                    .iter()
                    .any(|model| model.role == self.model_role)
        }) {
            self.model_role = ModelRole::Work;
        }
        if let Some(reply) = self.host.take_conversation_transfer() {
            if self
                .conversation_transfer
                .observe(reply, self.context.as_ref())
            {
                self.memory_retrieval.clear();
                self.memory_retrieval_until = None;
                self.selection_preview = None;
                self.selection_review = None;
                self.selection_approved = None;
                self.conversation_source = None;
                self.conversation_selection_pending = false;
                self.conversation_selection_turn = None;
                self.conversation_selection_until = None;
                self.conversation_history = None;
                self.conversation_history_expanded = false;
                self.clear_dialogue_scope();
            }
        }
        if self
            .memory_retrieval_until
            .is_some_and(|until| until <= Instant::now())
        {
            self.memory_retrieval.clear();
            self.memory_retrieval_until = None;
        }
        if self.details_open && self.host.gate.conversation_supported() {
            if let Some(context) = self
                .context
                .as_ref()
                .filter(|c| Some(*c) != self.conversation_requested.as_ref())
            {
                self.host.send(Request::ConversationControl {
                    context: context.clone(),
                    action: shared::ConversationAction::Inspect,
                });
                self.conversation_requested = Some(context.clone());
            }
        }
        if let Some(shared::Reply::ConversationContext {
            context,
            conversation_id,
            paused,
            selection_expires_in_ms,
            turn_id,
            used_turn_ids,
            used_turns,
            used_compacted_turn_ids,
            ..
        }) = self.host.take_conversation()
        {
            if self.context.as_ref() == Some(&context) {
                if self
                    .conversation_id
                    .as_deref()
                    .is_some_and(|previous| previous != conversation_id)
                {
                    self.clear_dialogue_scope();
                    self.conversation_history = None;
                    self.conversation_history_expanded = false;
                }
                if let Some(turn) = turn_id.as_deref() {
                    self.dialogue_save
                        .confirm_conversation(turn, &context, &conversation_id);
                }
                self.project_switch.acknowledge(&context, &conversation_id);
                self.conversation_id = Some(conversation_id);
                self.conversation_paused = paused;
                self.observe_conversation_selection(
                    turn_id.as_deref(),
                    selection_expires_in_ms,
                    Instant::now(),
                );
                if let Some(history) = self.conversation_history.as_mut() {
                    if turn_id.is_none() || paused {
                        *history = Default::default();
                        self.conversation_history_expanded = false;
                    } else if self.dialogue.as_ref().is_some_and(|(turn, origin)| {
                        turn_id.as_ref() == Some(turn) && origin == &context
                    }) {
                        // SharedHost supplies text only after validating the negotiated turn IDs.
                        *history = (used_turn_ids.len(), used_turns, used_compacted_turn_ids);
                    }
                }
            }
        }
        let retirement = self
            .host
            .gate
            .pending_retirement_boundary()
            .map(|(token, after)| (token.clone(), after));
        if self.retirement_armed != retirement {
            self.retirement_armed = retirement;
            if self.retirement_armed.is_some() {
                self.submission
                    .after
                    .store(self.generation, Ordering::Release);
                self.submission.pending.store(true, Ordering::Release);
            }
        }
        self.host.history.context_changed(self.context.as_ref());
        if self.host.history.revision() != self.history_text.0 {
            self.history_text = (
                self.host.history.revision(),
                self.host.history.text(self.context.as_ref()),
            );
        }
        while let Some(reply) = self.host.take_dialogue() {
            if let shared::Reply::Dialogue {
                turn_id,
                context,
                status,
                reply,
            } = reply
            {
                if self.dialogue_status.pending()
                    && self.context.as_ref() == Some(&context)
                    && self
                        .dialogue
                        .as_ref()
                        .is_some_and(|(id, origin)| id == &turn_id && origin == &context)
                {
                    let draft = self
                        .plans
                        .model_draft
                        .as_mut()
                        .filter(|draft| draft.matches(&context, &turn_id));
                    let generated = status == "generated";
                    if draft.is_none() {
                        self.dialogue_save
                            .observe(&turn_id, &context, &status, reply.as_deref());
                    }
                    self.dialogue_status = DialogueStatus::from_wire(&status);
                    if self.dialogue_status.state == DialogueState::Cancelled {
                        self.submission.trace.arm(Metric::Cancel, 1);
                    }
                    if reply.is_none() && !self.dialogue_status.pending() {
                        self.conversation_history = None;
                        self.conversation_history_expanded = false;
                    }
                    if let Some(draft) = draft {
                        if !self.dialogue_status.pending() {
                            if self.dialogue_status.state == DialogueState::Cancelled {
                                draft.cancel(&context, &turn_id);
                            } else {
                                draft.finish(
                                    &context,
                                    &turn_id,
                                    reply.as_deref().filter(|_| generated),
                                    jterm_core::review_input::contains_noncontrol_visual_spoofing,
                                );
                            }
                            if let Some(preview) = draft.view(&context) {
                                self.dialogue_reply = preview.status.into();
                            }
                        }
                    } else if let Some(reply) = reply {
                        self.dialogue_reply = reply;
                    }
                }
            }
        }
        if self
            .workspace_review
            .as_ref()
            .is_some_and(|review| Instant::now() >= review.deadline())
        {
            self.discard_workspace();
            self.workspace_notice = Some("Materials review expired. Review again.".into());
        }
        while let Some(reply) = self.host.take_context_access() {
            match reply {
                shared::Reply::ContextAccessReview { evidence } => {
                    if self.selection_preview.as_ref().is_some_and(|preview| {
                        selection_matches(self.context.as_ref(), preview, &evidence)
                    }) {
                        self.selection_review = Some(evidence);
                    }
                }
                reply => {
                    if let Some(review) = self.workspace_review.as_mut() {
                        match review.advance(reply) {
                            Ok(Some(request)) => self.send(request),
                            Ok(None) => {}
                            Err(reason) => {
                                self.discard_workspace();
                                self.workspace_notice = Some(reason.into());
                            }
                        }
                    }
                }
            }
        }
        while let Some(reply) = self.host.take_memory() {
            match reply {
                shared::Reply::MemoryScopes { scopes, next_after } => {
                    self.stored_scopes = scopes;
                    self.stored_scope_next = next_after;
                }
                shared::Reply::TaskScopes { scopes, next_after } => {
                    self.task_scopes = scopes;
                    self.scope_next = next_after;
                }
                shared::Reply::MemoryScopeReview {
                    context,
                    scope,
                    review_id,
                    digest,
                } if self.context.as_ref() == Some(&context) => {
                    self.scope_review = Some((context, scope, review_id, digest));
                }
                shared::Reply::MemoryTypedReview {
                    context,
                    kind,
                    review,
                } if self.context.as_ref() == Some(&context)
                    && self.memory_context.as_ref() == Some(&context)
                    && self.memory_typed_pending.as_ref().is_some_and(|pending| {
                        pending.0 == context && pending.1 == review.change && pending.2 == kind
                    }) =>
                {
                    self.memory_typed_pending = None;
                    self.memory_review_kind = Some(kind);
                    self.memory_review = Some((context, review));
                    self.memory_status =
                        "Review the exact kind and change before approving.".into();
                }
                shared::Reply::MemoryReview { context, review }
                    if self.memory_context.as_ref() == Some(&context)
                        && self.memory_typed_pending.is_none() =>
                {
                    self.memory_typed_pending = None;
                    self.memory_review_kind = None;
                    self.memory_review = Some((context, review));
                    self.memory_status = "Review required — not saved yet".into();
                }
                shared::Reply::MemoryResult { ref status, .. }
                    if status == "retrieval_scopes_updated" => {}
                shared::Reply::MemoryResult { ref status, .. }
                    if status == "scope_or_context_denied" =>
                {
                    self.memory_retrieval.clear();
                    self.memory_retrieval_until = None;
                    self.memory_status =
                        "Memory retrieval permissions could not be updated.".into();
                }
                shared::Reply::MemoryResult { status, .. } => {
                    self.memory_status = status;
                    self.memory_review = None;
                    self.memory_typed_pending = None;
                    self.memory_review_kind = None;
                    if let (Some(context), Some(scope)) =
                        (self.context.clone(), self.memory_scope())
                    {
                        self.memory_append = false;
                        self.memory_context = Some(context.clone());
                        self.send(Request::MemoryList {
                            context,
                            scope,
                            query: String::new(),
                            before_id: None,
                        });
                    }
                }
                reply => {
                    let Some(page) = work_card::memory_management_page(reply) else {
                        continue;
                    };
                    if self.memory_context.as_ref() == Some(&page.context)
                        && self.memory_scope().as_ref() == Some(&page.scope)
                    {
                        self.memory_entries = page.entries;
                        self.memory_next = page.next_before_id;
                        self.memory_append = false;
                        self.memory_paused = page.paused;
                        if self.memory_status == "No memory write receipt" {
                            self.memory_status = "Memory list received; no write receipt".into();
                        }
                    }
                }
            }
        }
        self.generation = self.generation.saturating_add(1);
        self.project_switch.expire(Instant::now()) || received || submitted != 0 || body != 0
    }
    fn needs_native_draw(&self) -> bool {
        self.submission.pending.load(Ordering::Acquire)
            || (self.body.frame().is_some() && self.submission.body_pending.load(Ordering::Acquire))
    }
    fn send(&mut self, r: Request) {
        self.host.send(r)
    }
    pub fn appearance(&mut self, skin: String, motion: String) {
        self.send(Request::Appearance { skin, motion });
        self.deadline = None;
        self.cache.clear();
    }
    pub fn task_result(&mut self, session: usize, exit: Option<i32>) {
        self.task_revision = self.task_revision.saturating_add(1);
        let task = *self.task_ids.entry(session).or_insert(self.task_revision);
        self.task_active.remove(&session);
        self.send(Request::TaskObservation {
            task_id: task_reference(self.host.gate.host_id(), session, task),
            context_revision: self.task_revision,
            status: match exit {
                Some(0) => shared::TaskStatus::Succeeded,
                Some(_) => shared::TaskStatus::Failed,
                None => shared::TaskStatus::Unknown,
            },
        });
    }
    fn sync_context(&mut self, pane: Option<usize>) {
        let Some(pane) = pane else {
            self.clear_consents();
            self.switch_draft(None);
            self.context = None;
            self.project_switch.observe_context(None);
            self.memory_review = None;
            self.memory_typed_pending = None;
            self.memory_review_kind = None;
            return;
        };
        let pane_id = format!("pane-{pane}");
        let task_id = self
            .task_ids
            .get(&pane)
            .map(|id| task_reference(self.host.gate.host_id(), pane, *id));
        let project_id = self.projects.get(&pane_id).cloned();
        if self.context.as_ref().is_none_or(|c| {
            c.pane_id != pane_id || c.task_id != task_id || c.project_id != project_id
        }) {
            self.context_revision = self.context_revision.saturating_add(1);
            let context = shared::ContextRef {
                host_id: self.host.gate.host_id().into(),
                pane_id,
                task_id,
                project_id,
                revision: self.context_revision,
            };
            self.clear_consents();
            self.switch_draft(Some(&context));
            self.context = Some(context.clone());
            self.project_switch.observe_context(Some(&context));
            self.memory_review = None;
            self.memory_typed_pending = None;
            self.memory_review_kind = None;
            self.memory_context = None;
            self.memory_next = None;
            self.memory_entries.clear();
            self.send(Request::ContextObserved { context });
        }
    }
    fn switch_draft(&mut self, next: Option<&shared::ContextRef>) {
        let next = next.map(draft_scope);
        let previous = self.context.as_ref().map(draft_scope);
        if previous != next {
            if let Some(previous) = previous {
                let draft = self.draft.text();
                if !draft.is_empty() {
                    if self.scoped_drafts.len() >= 32 {
                        self.scoped_drafts.pop_first();
                    }
                    self.scoped_drafts.insert(previous, draft);
                }
            }
            self.draft = next
                .and_then(|scope| self.scoped_drafts.remove(&scope))
                .map_or_else(text_editor::Content::new, |draft| {
                    text_editor::Content::with_text(&draft)
                });
        }
    }

    fn retire_retry_draft(&mut self) {
        if std::mem::take(&mut self.retry_draft) {
            self.draft = text_editor::Content::new();
        }
    }

    fn clear_dialogue_scope(&mut self) {
        self.retire_retry_draft();
        self.conversation_id = None;
        self.conversation_requested = None;
        self.dialogue = None;
        self.plans.model_draft = None;
        self.dialogue_save.clear();
        self.dialogue_reply.clear();
        self.earlier_replies.clear();
        self.expanded_code.clear();
        self.dialogue_status = DialogueStatus::READY;
    }

    fn archive_reply(&mut self, context: &shared::ContextRef) {
        if let Some((previous, _)) = self.dialogue.as_ref().filter(|(_, origin)| {
            origin == context
                && !self.dialogue_has_private_source
                && !self.dialogue_reply.is_empty()
        }) {
            if self.earlier_replies.len() == 8 {
                if let Some((expired, _)) = self.earlier_replies.pop_front() {
                    self.expanded_code.retain(|(turn, _)| turn != &expired);
                }
            }
            self.earlier_replies
                .push_back((previous.clone(), std::mem::take(&mut self.dialogue_reply)));
        }
        self.expanded_code.retain(|(turn, _)| {
            self.earlier_replies
                .iter()
                .any(|(previous, _)| previous == turn)
        });
    }

    fn draft_plan(&mut self, context: shared::ContextRef) -> Result<(), String> {
        if self.dialogue_status.pending() {
            return Err(
                "Wait for Eva to finish the current request before drafting a plan.".into(),
            );
        }
        if self.conversation_selection_pending
            || self
                .conversation_selection_until
                .is_some_and(|until| until > Instant::now())
        {
            return Err("Stop sharing selected text before drafting a plan.".into());
        }
        let prompt = self.plans.draft_prompt(&context)?;
        let turn_id = format!("frost-{}", uuid::Uuid::new_v4());
        let request = self.host.provider_card.dialogue(
            ModelRole::Work,
            turn_id.clone(),
            context.clone(),
            prompt,
            None,
        )?;
        self.archive_reply(&context);
        self.discard_workspace();
        self.retire_retry_draft();
        self.workspace_turn = None;
        self.dialogue_save.clear();
        self.dialogue_reply.clear();
        self.conversation_history = None;
        self.conversation_history_expanded = false;
        self.dialogue_has_private_source = true;
        self.dialogue_status = DialogueStatus::PREPARING;
        self.dialogue = Some((turn_id.clone(), context.clone()));
        self.plans.model_draft = Some(PlanDraft::pending(context, turn_id));
        self.plans.draft_error(String::new());
        self.send(request);
        Ok(())
    }

    fn failed_message(&self) -> Option<(&str, &str, &str)> {
        let (turn, origin) = self.dialogue.as_ref()?;
        let current = self.context.as_ref().filter(|current| *current == origin)?;
        let conversation = self.conversation_id.as_deref()?;
        if self.dialogue_status.pending() || self.workspace_turn.as_deref() == Some(turn) {
            return None;
        }
        let input = self
            .dialogue_save
            .editable_failure_input_in(turn, current, conversation)?;
        Some((turn, conversation, input))
    }

    fn can_fill_retry_draft(&self) -> bool {
        self.draft.is_empty()
            && self.selection_preview.is_none()
            && self.selection_review.is_none()
            && self.selection_approved.is_none()
    }

    pub(crate) fn discard_workspace(&mut self) {
        self.workspace_generation = self.workspace_generation.saturating_add(1);
        self.workspace_checking = false;
        if let Some(review) = self.workspace_review.take() {
            if self.host.gate.admits_work_card() {
                self.send(review.cancel());
            }
        }
        self.workspace_source = None;
        self.workspace_question.clear();
        self.workspace_text.clear();
    }
    fn clear_consents(&mut self) {
        self.discard_workspace();
        self.plans.clear_authority();
        self.clear_dialogue_scope();
        self.attention_review = None;
        self.proactivity_open = false;
        self.selection_preview = None;
        self.selection_review = None;
        self.selection_approved = None;
        self.conversation_source = None;
        self.conversation_paused = false;
        self.conversation_selection_pending = false;
        self.conversation_selection_turn = None;
        self.conversation_selection_until = None;
        self.conversation_history = None;
        self.conversation_history_expanded = false;
        self.memory_retrieval.clear();
        self.memory_retrieval_until = None;
        self.conversation_transfer.clear();
        self.model_role = ModelRole::Work;
        self.scope_review = None;
        self.managed_scope = None;
        self.memory_review = None;
        self.memory_typed_pending = None;
        self.memory_review_kind = None;
        self.memory_entries.clear();
        self.memory_context = None;
    }

    fn reply_code(&self, turn: &str, index: usize) -> Option<&str> {
        let current = self.dialogue.as_ref().filter(|(id, origin)| {
            id == turn
                && self
                    .context
                    .as_ref()
                    .is_some_and(|context| draft_scope(context) == draft_scope(origin))
        });
        let reply = if current.is_some() {
            self.dialogue_reply.as_str()
        } else {
            &self.earlier_replies.iter().find(|(id, _)| id == turn)?.1
        };
        match work_card::reply_parts(reply).into_iter().nth(index)? {
            ReplyPart::Code(code) => Some(code),
            ReplyPart::Text(_) => None,
        }
    }
    fn memory_scope(&self) -> Option<shared::MemoryScope> {
        if let Some(scope) = &self.managed_scope {
            return Some(scope.clone());
        }
        if self.memory_project {
            return self
                .context
                .as_ref()?
                .project_id
                .clone()
                .map(shared::MemoryScope::Project);
        }
        if self.memory_global {
            Some(shared::MemoryScope::Global)
        } else {
            self.context
                .as_ref()?
                .task_id
                .clone()
                .map(shared::MemoryScope::Task)
        }
    }
    fn propose(&mut self, change: shared::MemoryChange) {
        if let Some(context) = self.context.clone() {
            self.memory_context = Some(context.clone());
            self.memory_review = None;
            self.memory_typed_pending = None;
            self.memory_review_kind = None;
            self.send(Request::MemoryPropose { context, change });
            self.memory_status = "Proposal sent; not saved".into();
        }
    }
    fn conversation_control(
        &mut self,
        context: shared::ContextRef,
        action: shared::ConversationAction,
    ) {
        use shared::ConversationAction::*;
        self.send(Request::ConversationControl {
            context: context.clone(),
            action,
        });
        if action != Inspect {
            self.conversation_transfer.clear();
        }
        if matches!(action, New | Clear | Pause | RevokeSelection) {
            self.discard_workspace();
            self.selection_preview = None;
            self.selection_review = None;
            self.selection_approved = None;
            self.conversation_source = None;
            self.conversation_selection_pending = false;
            self.conversation_selection_turn = None;
            self.conversation_selection_until = None;
            self.conversation_history = None;
            self.conversation_history_expanded = false;
        }
        if matches!(action, New | Clear) {
            if !self.memory_retrieval.is_empty() {
                self.send_memory_retrieval(context, Vec::new());
            }
            self.clear_dialogue_scope();
        }
        if action == New {
            self.draft = text_editor::Content::new();
        }
    }

    fn observe_conversation_selection(
        &mut self,
        turn: Option<&str>,
        expires_in_ms: Option<u64>,
        now: Instant,
    ) {
        self.conversation_selection_until = expires_in_ms
            .filter(|ms| *ms > 0)
            .map(|ms| now + Duration::from_millis(ms));
        // An Inspect or grant reply has no turn ID and can predate a newer
        // grant request. A later ordinary message supplies an ordered receipt.
        if self.conversation_selection_until.is_some()
            && self
                .conversation_selection_turn
                .as_deref()
                .is_some_and(|expected| turn == Some(expected))
        {
            self.conversation_selection_pending = false;
            self.conversation_selection_turn = None;
        }
        if self.conversation_selection_until.is_none() && !self.conversation_selection_pending {
            self.conversation_source = None;
        }
    }

    fn send_memory_retrieval(
        &mut self,
        context: shared::ContextRef,
        scopes: Vec<shared::MemoryScope>,
    ) {
        self.memory_retrieval = scopes.clone();
        self.memory_retrieval_until =
            (!scopes.is_empty()).then(|| Instant::now() + Duration::from_secs(30 * 60));
        self.send(Request::MemoryUse { context, scopes });
    }

    fn set_selection_preview(
        &mut self,
        context: shared::ContextRef,
        text: String,
        source: String,
        one_use: bool,
    ) {
        if self.conversation_selection_until.is_some() {
            self.conversation_control(context.clone(), shared::ConversationAction::RevokeSelection);
        }
        self.selection_review = None;
        self.selection_once = one_use;
        self.selection_approved = None;
        self.selection_captured_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        self.selection_preview = Some((context, text, source));
    }

    fn interaction(&mut self, event: Event) {
        match event {
            Event::WorkspaceQuestion(packet, value) => {
                if !self.workspace_checking
                    && self
                        .workspace_review
                        .as_ref()
                        .is_some_and(|review| review.packet_id() == packet)
                    && value.len() <= 8192
                {
                    self.workspace_question = value;
                }
            }
            Event::WorkspaceCancel(packet) => {
                if self
                    .workspace_review
                    .as_ref()
                    .is_some_and(|review| review.packet_id() == packet)
                {
                    self.discard_workspace();
                }
            }
            Event::WorkspaceSend(_) => {}
            Event::Plans(event, context) => {
                self.plans.sync(
                    &mut self.host,
                    self.context.as_ref(),
                    Instant::now(),
                    self.details_open,
                );
                if self.details_open && self.context.as_ref() == Some(&context) {
                    if event == plans::Event::DraftWithEva {
                        if let Err(error) = self.draft_plan(context) {
                            self.plans.draft_error(error);
                        }
                    } else {
                        self.plans.update(&mut self.host, &context, event);
                    }
                }
            }
            Event::PlanCopy(_, _) => {}
            #[cfg(target_os = "linux")]
            Event::WaylandOwnerRegistration(sequence, outcome) => {
                self.wayland_owner
                    .complete(&mut self.host, sequence, outcome);
            }
            Event::OwnerDiagnosticsToggle
                if self.details_open && self.host.owner_diagnostics().is_some() =>
            {
                self.owner_diagnostics_open = !self.owner_diagnostics_open;
            }
            Event::LocatePreviousOwner if self.details_open && self.owner_diagnostics_open => {
                let _ = self.host.locate_previous_owner();
            }
            Event::ProactivityToggle => self.proactivity_open = !self.proactivity_open,
            Event::ProactivityControl(action, revision) => {
                if let Some(context) = self
                    .context
                    .as_ref()
                    .filter(|context| context.revision == revision)
                {
                    let _ = self.host.control_proactivity(context, action);
                }
            }
            Event::MemoryRetrievalPause(revision) => {
                if let Some(context) = self
                    .context
                    .clone()
                    .filter(|context| context.revision == revision)
                {
                    self.send_memory_retrieval(context, Vec::new());
                }
            }
            Event::MemoryRetrievalToggle(scope, selected, revision) => {
                if let Some(context) = self
                    .context
                    .clone()
                    .filter(|context| context.revision == revision)
                {
                    let allowed = match &scope {
                        shared::MemoryScope::Task(task) => context.task_id.as_ref() == Some(task),
                        shared::MemoryScope::Project(project) => {
                            context.project_id.as_ref() == Some(project)
                        }
                        shared::MemoryScope::Global => true,
                    };
                    if allowed && self.host.gate.admits_work_card() {
                        let mut scopes = self
                            .memory_retrieval_until
                            .filter(|until| *until > Instant::now())
                            .map_or_else(Vec::new, |_| self.memory_retrieval.clone());
                        scopes.retain(|old| old != &scope);
                        if selected {
                            scopes.push(scope);
                        }
                        if scopes != self.memory_retrieval {
                            self.send_memory_retrieval(context, scopes);
                        }
                    }
                }
            }
            Event::ModelRole(role) => self.model_role = role,
            Event::ProviderToggle => self.provider_open = !self.provider_open,
            Event::ProviderMode(mode) => {
                self.provider_notice = self.host.set_cloud_mode(mode).err()
            }
            Event::ProviderCheck(live) => {
                self.provider_notice = self.host.check_provider(self.model_role, live).err()
            }
            Event::ConversationTransferToggle => {
                self.conversation_transfer_open = !self.conversation_transfer_open;
            }
            Event::ConversationTransferInput(input) => self.conversation_transfer.set_input(&input),
            Event::ConversationTransferExport(revision)
            | Event::ConversationTransferRevoke(revision)
            | Event::ConversationTransferImport(revision) => {
                if self.host.gate.conversation_transfer_supported() {
                    if let Some(context) = self.context.clone().filter(|c| c.revision == revision) {
                        let request = match event {
                            Event::ConversationTransferExport(_) => {
                                Some(Request::ConversationTransferExport { context })
                            }
                            Event::ConversationTransferRevoke(_) => {
                                Some(Request::ConversationTransferRevoke { context })
                            }
                            Event::ConversationTransferImport(_) => {
                                self.discard_workspace();
                                self.conversation_transfer.import(context)
                            }
                            _ => unreachable!("transfer events only"),
                        };
                        if let Some(request) = request {
                            self.send(request);
                        }
                    }
                }
            }
            Event::ConversationControl(action, revision) => {
                if self.host.gate.conversation_supported() {
                    if let Some(context) = self.context.clone().filter(|c| c.revision == revision) {
                        self.conversation_control(context, action);
                    }
                }
            }
            Event::ProjectConversationStart(revision) => {
                if let Some(context) = self.context.clone().filter(|context| {
                    context.revision == revision
                        && self.host.gate.admits_work_card()
                        && self.host.gate.conversation_supported()
                        && self.details_open
                        && !self.dialogue_status.pending()
                }) {
                    if self.project_switch.start_here(&context) {
                        let draft = (!self.retry_draft).then(|| std::mem::take(&mut self.draft));
                        self.conversation_control(context, shared::ConversationAction::New);
                        if let Some(draft) = draft {
                            self.draft = draft;
                        }
                    }
                }
            }
            Event::SelectionCancel => {
                self.selection_preview = None;
                self.selection_review = None;
                self.selection_approved = None;
            }
            Event::SelectionReview(rev, source_event_id) => {
                if let Some((context, text, source)) =
                    self.selection_preview.clone().filter(|(c, _, source)| {
                        c.revision == rev
                            && self.context.as_ref() == Some(c)
                            && source == &source_event_id
                    })
                {
                    self.send(Request::ContextAccessRequested {
                        context,
                        text,
                        source_event_id: source,
                        captured_at_ms: self.selection_captured_at,
                    });
                }
            }
            Event::SelectionApprove(id, rev, reuse) => {
                if let Some(evidence) = self.selection_review.clone().filter(|e| {
                    e.consent_id == id
                        && e.context.revision == rev
                        && self.context.as_ref() == Some(&e.context)
                        && (!reuse || !self.selection_once)
                }) {
                    let context = evidence.context.clone();
                    let request = if reuse && self.host.gate.conversation_supported() {
                        self.conversation_source = Some(evidence.clone());
                        self.conversation_selection_pending = true;
                        self.conversation_selection_turn = None;
                        Request::ConversationSelectionGrant {
                            context,
                            consent_id: id,
                        }
                    } else {
                        Request::ContextAccessGranted {
                            context,
                            consent_id: id,
                        }
                    };
                    self.send(request);
                    self.selection_approved = Some(evidence);
                    self.selection_review = None;
                    self.selection_preview = None;
                }
            }
            Event::ProjectDraft(v) => self.project_draft = v.chars().take(96).collect(),
            Event::ProjectAssign(rev) => {
                if let Some(c) = self.context.clone().filter(|c| c.revision == rev) {
                    let name = self.project_draft.trim().to_owned();
                    if name.is_empty() {
                        self.projects.remove(&c.pane_id);
                    } else if shared::valid_scope(&shared::MemoryScope::Project(name.clone())) {
                        self.projects.insert(c.pane_id.clone(), name);
                    } else {
                        self.memory_status = "Invalid project ID".into();
                        return;
                    }
                    // A named-project change creates a fresh local task scope. Never
                    // rebind an archived task's immutable project ownership.
                    if c.project_id != self.projects.get(&c.pane_id).cloned() {
                        if let Some(pane) = c
                            .pane_id
                            .strip_prefix("pane-")
                            .and_then(|id| id.parse::<usize>().ok())
                        {
                            if self.task_ids.contains_key(&pane) {
                                self.task_revision = self.task_revision.saturating_add(1);
                                self.task_ids.insert(pane, self.task_revision);
                                self.running_task = None;
                            }
                        }
                    }
                    self.clear_consents();
                    self.switch_draft(None);
                    self.context = None;
                }
            }
            Event::MemoryProject(v) => {
                self.memory_project = v;
                self.memory_global = false;
                self.managed_scope = None;
                self.memory_entries.clear();
                self.memory_review = None;
                self.memory_typed_pending = None;
                self.memory_review_kind = None;
            }
            Event::StoredScopeDiscover(after) => self.send(Request::MemoryScopes { after }),
            Event::ScopeDiscover(after) => self.send(Request::TaskScopes { after }),
            Event::ArchiveDraft(v) => self.archive_draft = v.chars().take(128).collect(),
            Event::ArchiveProject(v) => self.archive_project = v,
            Event::ScopeCurrent => {
                self.managed_scope = None;
                self.scope_review = None;
                self.memory_entries.clear();
                self.memory_review = None;
                self.memory_typed_pending = None;
                self.memory_review_kind = None;
            }
            Event::ScopeReview(scope, rev) => {
                if let Some(context) = self.context.clone().filter(|c| c.revision == rev) {
                    self.send(Request::MemoryScopeReviewRequested { context, scope });
                }
            }
            Event::ScopeApprove(id, digest, rev) => {
                if let Some((context, scope, review_id, exact)) =
                    self.scope_review.clone().filter(|pending| {
                        scope_approval_matches(self.context.as_ref(), pending, &id, &digest, rev)
                    })
                {
                    self.send(Request::MemoryScopeApprove {
                        context: context.clone(),
                        review_id,
                        digest: exact,
                    });
                    self.managed_scope = Some(scope.clone());
                    self.scope_review = None;
                    self.memory_review = None;
                    self.memory_typed_pending = None;
                    self.memory_review_kind = None;
                    self.memory_entries.clear();
                    self.memory_context = Some(context.clone());
                    self.send(Request::MemoryList {
                        context,
                        scope,
                        query: String::new(),
                        before_id: None,
                    });
                }
            }
            Event::ForceClose(revision) => {
                crate::close_diagnostics::record(false, || {
                    format!(
                    "force_close callback_revision={} current_revision={} closing={} paused={} accepted={}",
                    revision, self.close_ui_revision, self.closing, self.close_paused_for_work,
                    self.closing && !self.close_paused_for_work && revision == self.close_ui_revision)
                });
                if self.closing && !self.close_paused_for_work && revision == self.close_ui_revision
                {
                    self.force_close = true;
                }
            }
            Event::KeepOpen(revision) => {
                if self.closing && self.close_guarded && revision == self.close_ui_revision {
                    self.keep_window_open();
                }
            }
            Event::Quiet(quiet) => self.send(Request::Comfort {
                quiet,
                night: self.host.gate.night(),
            }),
            Event::Night(night) => self.send(Request::Comfort {
                quiet: self.host.gate.quiet(),
                night,
            }),
            Event::InputFocus(v) => self.input_focused = v,
            Event::DraftAction(action, revision)
                if self.context.as_ref().map_or(0, |context| context.revision) == revision =>
            {
                // Iced consumes editor keys before the window keyboard route.
                // Preserve the body cooldown for these local editing events.
                self.input();
                if !action.is_edit() {
                    self.draft.perform(action);
                    return;
                }
                if matches!(&action, text_editor::Action::Edit(text_editor::Edit::Paste(text)) if text.len() > 8192)
                {
                    return;
                }
                let previous = self.draft.text();
                self.draft.perform(action);
                if self.draft.text().chars().count() > 2048 {
                    self.draft = text_editor::Content::with_text(&previous);
                }
                if self.retry_draft && self.draft.is_empty() {
                    // Retire the editor's undo buffer as well as the restored text.
                    self.retire_retry_draft();
                }
            }
            Event::Submit(expected) => {
                if let Some(context) = self.context.clone().filter(|c| c.revision == expected) {
                    if self.retry_draft && self.failed_message().is_none() {
                        self.retire_retry_draft();
                        return;
                    }
                    let draft = self.draft.text();
                    if !draft.trim().is_empty() && !self.dialogue_status.pending() {
                        self.input();
                        let turn_id = format!("frost-{}", uuid::Uuid::new_v4());
                        let request = self.host.provider_card.dialogue(
                            self.model_role,
                            turn_id.clone(),
                            context.clone(),
                            draft.clone(),
                            self.selection_approved
                                .clone()
                                .filter(|evidence| evidence.context == context),
                        );
                        let request = match request {
                            Ok(request) => request,
                            Err(reason) => {
                                self.dialogue_status =
                                    DialogueStatus::new(DialogueState::NeedsYou, reason);
                                return;
                            }
                        };
                        self.archive_reply(&context);
                        if self.conversation_selection_pending {
                            self.conversation_selection_turn = Some(turn_id.clone());
                        }
                        self.discard_workspace();
                        self.workspace_turn = None;
                        self.dialogue_has_private_source = self.selection_approved.is_some()
                            || self.conversation_selection_until.is_some()
                            || !self.memory_retrieval.is_empty()
                            || !self.host.gate.conversation_supported();
                        self.dialogue = Some((turn_id.clone(), context.clone()));
                        self.conversation_history = Some(Default::default());
                        self.conversation_history_expanded = false;
                        self.dialogue_reply.clear();
                        self.dialogue_status = DialogueStatus::PREPARING;
                        self.draft = text_editor::Content::new();
                        self.retry_draft = false;
                        self.dialogue_save.begin(&turn_id, &context, &draft);
                        if let Some(conversation) = self.conversation_id.as_deref() {
                            self.dialogue_save.confirm_conversation(
                                &turn_id,
                                &context,
                                conversation,
                            );
                        }
                        self.selection_approved = None;
                        self.conversation_transfer.clear();
                        self.model_role = ModelRole::Work;
                        self.send(request);
                    }
                }
            }
            Event::HistorySourcesToggle(turn, revision) => {
                if self.dialogue.as_ref().is_some_and(|(current, origin)| {
                    current == &turn
                        && origin.revision == revision
                        && self.context.as_ref() == Some(origin)
                }) && self.conversation_history.as_ref().is_some_and(
                    |(_, entries, compacted)| !entries.is_empty() || !compacted.is_empty(),
                ) {
                    self.conversation_history_expanded = !self.conversation_history_expanded;
                }
            }
            Event::HistoryScope(label) => {
                if let Some(scope) = shared::history::SCOPES
                    .into_iter()
                    .find(|s| shared::history::scope_label(*s) == label)
                {
                    self.host.history.set_scope(scope);
                }
            }
            Event::VoiceTextReview(expected) | Event::VoiceTextForget(expected) => {
                let review = matches!(event, Event::VoiceTextReview(_));
                let result = match self.context.clone().filter(|c| c.revision == expected) {
                    None => Err("Focus a terminal pane first."),
                    Some(context) if review => match self.memory_scope() {
                        None => Err("Choose the current task/project or explicitly choose Global."),
                        Some(scope) => {
                            self.memory_review = None;
                            self.memory_typed_pending = None;
                            self.memory_review_kind = None;
                            self.memory_context = Some(context.clone());
                            self.host.request_voice_text_review(&context, scope)
                        }
                    },
                    Some(context) => self.host.forget_voice_text(&context),
                };
                self.voice_text_error = result
                    .err()
                    .map(|message| (message.to_owned(), self.host.voice_text.revision()));
            }
            Event::HistoryLoad(older, expected) => {
                let result = match self.context.clone().filter(|c| c.revision == expected) {
                    Some(context) => {
                        self.send(Request::ContextObserved {
                            context: context.clone(),
                        });
                        self.host.request_history(&context, older)
                    }
                    None => Err("Focus a terminal pane first."),
                };
                self.history_error = result
                    .err()
                    .map(|message| (message.to_owned(), self.host.history.revision()));
            }
            Event::DialogueSave(turn, revision) => {
                if let Some(context) = self.context.as_ref().filter(|c| c.revision == revision) {
                    if let Some(scope) = self.memory_scope() {
                        match self.dialogue_save.proposal(&turn, context, scope) {
                            Ok(change) => self.propose(change),
                            Err(reason) => self.memory_status = reason.into(),
                        }
                    } else {
                        self.memory_status =
                            "Choose the current task/project or explicitly choose Global.".into();
                    }
                }
            }
            Event::ReplySeen(expected) => {
                if !self.dialogue_reply.is_empty() {
                    if let Some((turn_id, _)) =
                        self.dialogue.as_ref().filter(|(id, _)| id == &expected)
                    {
                        self.send(Request::DialogueDisplayed {
                            turn_id: turn_id.clone(),
                        });
                    }
                }
            }
            Event::ReplyCodeToggle(turn, index) => {
                if self.reply_code(&turn, index).is_some() {
                    let key = (turn, index);
                    if !self.expanded_code.remove(&key) {
                        self.expanded_code.insert(key);
                    }
                }
            }
            Event::ReplyLatest => self.conversation_history_expanded = false,
            // The card shows a notice; the user confirms it was seen or closes it.
            Event::NoticeSeen(notice_id) => self.host.notice_displayed(&notice_id),
            Event::NoticeDismiss(notice_id) => self.host.dismiss_notice(&notice_id),
            // Proposals change nothing until the user approves the exact text shown.
            Event::ProposalApprove(id) => {
                if self.plans.manages_proposal(&id) || self.host.proposals.is_plan_bound(&id) {
                    self.host
                        .proposals
                        .local_status("Approve this suggestion from its bound plan node.");
                } else {
                    self.host.approve_proposal(&id);
                }
            }
            Event::ProposalDecline(id) => self.host.decline_proposal(&id),
            Event::WatchTask => {
                if let Some(context) = self.context.clone() {
                    if let Err(reason) = self.host.watch_task(&context) {
                        self.host.proposals.local_status(reason);
                    }
                }
            }
            Event::GoalStop(goal_id) => self.host.cancel_goal(&goal_id),
            Event::CancelDialogue(expected) => {
                if let Some((turn_id, context)) =
                    self.dialogue.as_ref().filter(|(id, _)| id == &expected)
                {
                    if let Some(draft) = self.plans.model_draft.as_mut() {
                        draft.cancel(context, turn_id);
                    }
                    self.conversation_history = None;
                    self.conversation_history_expanded = false;
                    self.send(Request::DialogueCancel {
                        turn_id: turn_id.clone(),
                    });
                }
            }
            Event::MemoryGlobal(v) => {
                self.memory_global = v;
                self.memory_project = false;
                self.managed_scope = None;
                self.memory_entries.clear();
                self.memory_review = None;
                self.memory_typed_pending = None;
                self.memory_review_kind = None;
            }
            Event::MemoryKey(v) => self.memory_key = v.chars().take(128).collect(),
            Event::MemoryValue(v) => self.memory_value = v.chars().take(1024).collect(),
            Event::MemoryKind(label) => {
                if self.host.gate.memory_typed_supported() {
                    if let Some(kind) = [
                        shared::MemoryManagementKind::Note,
                        shared::MemoryManagementKind::Preference,
                        shared::MemoryManagementKind::ProjectKnowledge,
                        shared::MemoryManagementKind::Experience,
                        shared::MemoryManagementKind::Procedure,
                    ]
                    .into_iter()
                    .find(|kind| work_card::memory_kind_label(*kind) == label)
                    {
                        self.memory_kind = kind;
                    }
                }
            }
            Event::MemoryMore => {
                if let (Some(context), Some(scope), Some(before)) =
                    (self.context.clone(), self.memory_scope(), self.memory_next)
                {
                    self.memory_append = true;
                    self.send(Request::MemoryList {
                        context,
                        scope,
                        query: String::new(),
                        before_id: Some(before),
                    });
                }
            }
            Event::MemoryList => {
                self.memory_append = false;
                if let (Some(context), Some(scope)) = (self.context.clone(), self.memory_scope()) {
                    self.memory_context = Some(context.clone());
                    self.send(Request::MemoryList {
                        context,
                        scope,
                        query: String::new(),
                        before_id: None,
                    });
                }
            }
            Event::MemoryReportSource(id, revision, expected) => {
                let Some(context) = self
                    .context
                    .as_ref()
                    .filter(|context| context.revision == expected)
                else {
                    return;
                };
                let Some(row) = self
                    .memory_entries
                    .iter()
                    .find(|row| row.entry.id == id && row.entry.revision == revision)
                else {
                    self.memory_status = "The selected memory changed. Reload its scope.".into();
                    return;
                };
                if let Err(reason) = self.plans.model.open_memory_report_source(
                    &mut self.host,
                    context,
                    row,
                    Instant::now(),
                ) {
                    self.memory_status = reason;
                }
            }
            Event::MemorySave(expected) => {
                if self.context.as_ref().is_none_or(|c| c.revision != expected) {
                    return;
                }
                if let Some(scope) = self.memory_scope() {
                    if !self.memory_key.trim().is_empty() && !self.memory_value.trim().is_empty() {
                        let existing = self.memory_entries.iter().find(|row| {
                            row.entry.key == self.memory_key && row.entry.scope == scope
                        });
                        let kind = match existing {
                            Some(row) => match row.metadata.as_ref() {
                                Some(metadata) => metadata.kind,
                                None if self.memory_kind == shared::MemoryManagementKind::Note => {
                                    shared::MemoryManagementKind::Note
                                }
                                None => {
                                    self.memory_status =
                                        "Refresh the memory metadata before editing its kind."
                                            .into();
                                    return;
                                }
                            },
                            None => self.memory_kind,
                        };
                        let change = shared::MemoryChange::Put {
                            scope,
                            key: self.memory_key.clone(),
                            value: self.memory_value.clone(),
                            source_event_id: format!("frost-memory-{}", uuid::Uuid::new_v4()),
                            expected_revision: existing.map(|row| row.entry.revision),
                            expires_at: existing.and_then(|row| row.entry.expires_at),
                        };
                        if kind == shared::MemoryManagementKind::Note {
                            self.propose(change);
                        } else if self.host.gate.memory_typed_supported() {
                            let context = self.context.clone().expect("validated context");
                            self.memory_context = Some(context.clone());
                            self.memory_review = None;
                            self.memory_typed_pending = None;
                            self.memory_review_kind = None;
                            self.memory_typed_pending =
                                Some((context.clone(), change.clone(), kind));
                            self.send(Request::MemoryProposeTyped {
                                context,
                                change,
                                kind,
                            });
                            self.memory_status =
                                "Proposal sent; review required before saving.".into();
                        } else {
                            self.memory_status =
                                "Update the Eva coordinator to save typed memories.".into();
                        }
                    }
                }
            }
            Event::MemoryConfidence(value) => {
                self.memory_confidence = value.chars().take(4).collect();
            }
            Event::MemoryHalfLife(value) => {
                self.memory_half_life_days = value.chars().take(12).collect();
            }
            Event::MemoryAssess(id, revision, expected) => {
                if self
                    .context
                    .as_ref()
                    .is_none_or(|context| context.revision != expected)
                    || !self.host.gate.memory_confidence_supported()
                {
                    return;
                }
                let Some(entry) = self
                    .memory_entries
                    .iter()
                    .map(|row| &row.entry)
                    .find(|entry| entry.id == id && entry.revision == revision)
                else {
                    self.memory_status = "Reload the memory before assessing it.".into();
                    return;
                };
                match work_card::memory_confidence_change(
                    entry,
                    &self.memory_confidence,
                    &self.memory_half_life_days,
                ) {
                    Ok(change) => self.propose(change),
                    Err(reason) => self.memory_status = reason.into(),
                }
            }
            Event::MemoryDelete(id, expected_revision, expected) => {
                if self.context.as_ref().is_none_or(|c| c.revision != expected) {
                    return;
                }
                self.propose(shared::MemoryChange::Delete {
                    id,
                    expected_revision,
                })
            }
            Event::MemoryClear(expected) => {
                if self.context.as_ref().is_none_or(|c| c.revision != expected) {
                    return;
                }
                if let Some(scope) = self.memory_scope() {
                    self.propose(shared::MemoryChange::Clear { scope });
                }
            }
            Event::MemoryApprove(id, digest, expected) => {
                if !self.memory_review.as_ref().is_some_and(|pending| {
                    review_matches(self.context.as_ref(), pending, id, &digest, expected)
                }) {
                    return;
                }
                if let Some((context, review)) = self.memory_review.take() {
                    if self.context.as_ref() == Some(&context) {
                        self.send(Request::MemoryApprove {
                            context,
                            review_id: review.id,
                            digest: review.digest,
                        });
                        self.memory_status =
                            "Approval submitted; awaiting actual write receipt".into();
                    } else {
                        self.memory_status = "Context changed; review again".into();
                    }
                }
            }
            Event::MemoryCancel => {
                if let Some((_, review)) = self.memory_review.take() {
                    self.send(Request::MemoryCancel {
                        review_id: review.id,
                    });
                }
            }
            Event::MemoryPause(paused) => self.send(Request::MemoryPause { paused }),
            _ => {}
        }
    }
    pub fn request_close(&mut self) {
        self.expression = None;
        self.discard_workspace();
        if !self.closing {
            #[cfg(target_os = "linux")]
            self.wayland_owner.clear();
            self.close_ui_revision = self.close_ui_revision.saturating_add(1);
            self.force_close = false;
            self.closing = true;
            self.body.clear();
            self.deadline = None;
            self.input_until = None;
            self.send(Request::Withdraw);
        }
    }
    pub fn request_guarded_close(&mut self, terminal_work_confirmed: bool) {
        crate::close_diagnostics::record(false, || {
            format!(
                "request_guarded_close current_revision={} closing={} paused={}",
                self.close_ui_revision, self.closing, self.close_paused_for_work
            )
        });
        if self.close_paused_for_work {
            self.close_ui_revision = self.close_ui_revision.saturating_add(1);
        }
        self.close_guarded = true;
        self.close_paused_for_work = false;
        self.request_close();
        self.terminal_work_confirmed |= terminal_work_confirmed;
    }
    pub fn guarded_close_waiting(&self) -> bool {
        self.closing && self.close_guarded && !self.close_paused_for_work
    }
    pub fn terminal_close_check_required(&self) -> bool {
        self.guarded_close_waiting() && !self.terminal_close_confirmed()
    }
    pub fn terminal_close_confirmed(&self) -> bool {
        self.terminal_work_confirmed || self.force_close
    }
    pub fn pause_close_for_work(&mut self) {
        crate::close_diagnostics::record(false, || {
            format!(
                "pause_close_for_work current_revision={} closing={} paused={}",
                self.close_ui_revision, self.closing, self.close_paused_for_work
            )
        });
        if self.closing && self.close_guarded && !self.close_paused_for_work {
            // Keep the exact in-flight withdrawal/proof. Ending the new work
            // must not itself authorize a GUI exit.
            self.close_paused_for_work = true;
            self.close_ui_revision = self.close_ui_revision.saturating_add(1);
        }
    }
    pub fn allow_final_session_close(&mut self) {
        self.close_ui_revision = self.close_ui_revision.saturating_add(1);
        // The final pane has its own process confirmation/completion path.
        self.close_guarded = false;
        self.close_paused_for_work = false;
    }
    pub fn keep_window_open(&mut self) {
        crate::close_diagnostics::record(false, || {
            format!(
                "keep_window_open current_revision={} closing={} paused={}",
                self.close_ui_revision, self.closing, self.close_paused_for_work
            )
        });
        self.close_ui_revision = self.close_ui_revision.saturating_add(1);
        self.closing = false;
        self.close_guarded = false;
        self.close_paused_for_work = false;
        self.force_close = false;
        self.terminal_work_confirmed = false;
        self.body.clear();
        self.deadline = None;
        // Preserve the actual in-flight Submission and retirement token.
        self.host.cancel_withdrawal();
    }
    pub fn route_close_escape(&mut self, event: &iced::keyboard::Event, focused: bool) -> bool {
        use iced::keyboard::{key::Named, Event, Key};
        if self.expression.is_some() {
            if matches!(
                event,
                Event::KeyPressed {
                    key: Key::Named(Named::Escape),
                    ..
                }
            ) {
                self.cancel_key.press(true, false);
                self.expression = None;
            }
            return true;
        }
        match event {
            Event::KeyPressed {
                key: Key::Named(Named::Escape),
                repeat,
                ..
            } => match self.cancel_key.press(self.guarded_close_waiting(), *repeat) {
                shared::CancelKeyAction::Cancel => {
                    self.keep_window_open();
                    return true;
                }
                shared::CancelKeyAction::Suppress => return true,
                shared::CancelKeyAction::Pass => {}
            },
            Event::KeyReleased {
                key: Key::Named(Named::Escape),
                ..
            } => return self.cancel_key.release(focused),
            Event::KeyPressed { .. } => self.cancel_key.other_input(),
            _ => {}
        }
        false
    }
    pub fn cancel_key_focus_lost(&mut self) {
        self.cancel_key.focus_lost();
        self.expression = None;
    }
    pub fn ready_to_close(&self) -> bool {
        self.closing
            && !self.close_paused_for_work
            && (self.force_close || self.host.gate.withdrawal_accepted())
    }
    pub fn close(&mut self) {
        if let Some(owner) = self.x11_owner.as_mut() {
            owner.cancel();
        }
        #[cfg(target_os = "linux")]
        self.wayland_owner.clear();
        self.closed = true;
        self.expression = None;
        self.registration = None;
        self.body.clear();
        self.deadline = None;
        self.submission.pending.store(false, Ordering::Release);
        // Never manufacture surface destruction proof from CloseRequested.
        self.send(Request::Focus { focused: false });
    }
    pub fn subscription(&self) -> iced::Subscription<Message> {
        if self.closed {
            return iced::Subscription::none();
        }
        let mut subscriptions = vec![iced::Subscription::run_with(self.wake.clone(), |key| {
            let receiver = key.signal.subscribe();
            iced::futures::stream::unfold((receiver, true), |(mut receiver, first)| async move {
                if first || receiver.changed().await.is_ok() {
                    Some((Message::Eva(Event::Wake), (receiver, false)))
                } else {
                    None
                }
            })
        })];
        if let Some((performance, started)) = &self.expression {
            let elapsed = started.elapsed();
            let at = *started + elapsed + performance.next_wake(elapsed).unwrap_or_default();
            subscriptions.push(iced::Subscription::run_with((self.wake.id, at), |key| {
                let at = key.1;
                iced::futures::stream::once(async move {
                    tokio::time::sleep_until(at.into()).await;
                    Message::Eva(Event::ExpressionTick)
                })
            }));
        }
        if let Some((generation, at)) = self.deadline {
            subscriptions.push(iced::Subscription::run_with(
                (self.wake.id, generation, at),
                |key| {
                    let (_, generation, at) = *key;
                    iced::futures::stream::once(async move {
                        tokio::time::sleep_until(at.into()).await;
                        Message::Eva(Event::Animate(generation))
                    })
                },
            ));
        }
        if let Some(at) = self.input_until {
            subscriptions.push(iced::Subscription::run_with(
                (self.wake.id, self.input_generation, at),
                |key| {
                    let (_, generation, at) = *key;
                    iced::futures::stream::once(async move {
                        tokio::time::sleep_until(at.into()).await;
                        Message::Eva(Event::InputIdle(generation))
                    })
                },
            ));
        }
        if let Some(at) = self.project_switch.return_deadline() {
            subscriptions.push(iced::Subscription::run_with((self.wake.id, at), |key| {
                let (_, at) = *key;
                iced::futures::stream::once(async move {
                    tokio::time::sleep_until(at.into()).await;
                    Message::Eva(Event::Wake)
                })
            }));
        }
        if let Some(at) = self
            .workspace_review
            .as_ref()
            .map(|review| review.deadline())
        {
            subscriptions.push(iced::Subscription::run_with(
                (self.wake.id, at, "workspace-review"),
                |key| {
                    let (_, at, _) = *key;
                    iced::futures::stream::once(async move {
                        tokio::time::sleep_until(at.into()).await;
                        Message::Eva(Event::Wake)
                    })
                },
            ));
        }
        if let Some(at) = self.plans.deadline() {
            subscriptions.push(iced::Subscription::run_with(
                (self.wake.id, at, "project-plans"),
                |key| {
                    let (_, at, _) = *key;
                    iced::futures::stream::once(async move {
                        tokio::time::sleep_until(at.into()).await;
                        Message::Eva(Event::Wake)
                    })
                },
            ));
        }
        #[cfg(target_os = "linux")]
        if let Some(at) = self.wayland_owner.retry_at() {
            subscriptions.push(iced::Subscription::run_with(
                (self.wake.id, at, "owner-registration"),
                |key| {
                    let (_, at, _) = *key;
                    iced::futures::stream::once(async move {
                        tokio::time::sleep_until(at.into()).await;
                        Message::Eva(Event::Wake)
                    })
                },
            ));
        }
        if let Some(at) = self.x11_owner.as_ref().and_then(|owner| owner.wake_at()) {
            subscriptions.push(iced::Subscription::run_with(
                (self.wake.id, at, "native-x11-startup"),
                |key| {
                    let (_, at, _) = *key;
                    iced::futures::stream::once(async move {
                        tokio::time::sleep_until(at.into()).await;
                        Message::Eva(Event::Wake)
                    })
                },
            ));
        }
        iced::Subscription::batch(subscriptions)
    }
}
impl Drop for Eva {
    fn drop(&mut self) {
        self.close();
    }
}
impl Frost {
    /// Runs before every reducer, so replacement cannot send a new UI request.
    pub(crate) fn check_eva_native_x11_source(&mut self) {
        if let Some(eva) = self.eva.as_mut() {
            if !eva.closed && !eva.closing {
                if let Some(owner) = eva.x11_owner.as_mut() {
                    owner.poll(&mut eva.host, self.owner_window);
                }
            }
        }
    }
    pub(crate) fn abandon_eva_native_x11_source(&mut self) {
        if let Some(eva) = self.eva.as_mut() {
            if let Some(owner) = eva.x11_owner.as_mut() {
                owner.cancel();
                eva.host.abandon_native_surface();
            }
        }
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn register_eva_wayland_owner(&mut self) -> iced::Task<Message> {
        let Some(eva) = self.eva.as_mut() else {
            return iced::Task::none();
        };
        if eva.closed || eva.closing {
            eva.wayland_owner.clear();
            return iced::Task::none();
        }
        eva.wayland_owner.task(&mut eva.host, self.owner_window)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn clear_eva_wayland_owner(&mut self) {
        if let Some(eva) = self.eva.as_mut() {
            eva.wayland_owner.clear();
        }
    }

    pub(crate) fn eva_work_card_open(&self) -> bool {
        self.eva.as_ref().is_some_and(|eva| eva.details_open)
    }

    pub(crate) fn eva_palette_composer_revision(&self) -> Option<u64> {
        self.eva
            .as_ref()
            .filter(|eva| eva.details_open && !self.config_panel_open)
            .map(|eva| eva.context.as_ref().map_or(0, |context| context.revision))
    }

    pub(crate) fn eva_trace_widget<'a>(
        &self,
        content: impl Into<Element<'a, Message>>,
        metric: Metric,
        value: u64,
    ) -> Element<'a, Message> {
        let content = content.into();
        if let Some(eva) = self
            .eva
            .as_ref()
            .filter(|eva| eva.submission.trace.enabled())
        {
            let submission = Arc::clone(&eva.submission);
            Element::new(crate::eva_trace_widget::Observed {
                content,
                drawn: move || submission.trace.drawn(metric, value),
            })
        } else {
            content
        }
    }

    pub(crate) fn close_eva_work_card(&mut self) {
        if self.eva_work_card_open() {
            self.eva_event(Event::ToggleDetails);
        }
    }

    pub(crate) fn eva_plan_copy(
        &self,
        kind: plans::CopyKind,
        context: &shared::ContextRef,
    ) -> Option<String> {
        let eva = self.eva.as_ref().filter(|eva| {
            eva.details_open
                && eva.host.gate.admits_work_card()
                && eva.context.as_ref() == Some(context)
        })?;
        eva.plans.copy(kind, context)
    }

    pub(crate) fn eva_reply_code(&self, turn: &str, index: usize) -> Option<String> {
        let eva = self.eva.as_ref().filter(|eva| eva.details_open)?;
        eva.reply_code(turn, index).map(str::to_owned)
    }

    pub(crate) fn eva_edit_failed_message(
        &mut self,
        expected_turn: &str,
        expected_revision: u64,
        expected_conversation: &str,
    ) -> bool {
        if !self.focused || self.native_enter_ownership.lock().ime_composing() {
            return false;
        }
        let Some(pane) = self.sessions.get(self.active).map(|session| session.id) else {
            return false;
        };
        let Some(eva) = self.eva.as_mut().filter(|eva| {
            eva.details_open && eva.host.gate.admits_work_card() && eva.can_fill_retry_draft()
        }) else {
            return false;
        };
        if eva.context.as_ref().is_none_or(|context| {
            context.revision != expected_revision || context.pane_id != format!("pane-{pane}")
        }) {
            return false;
        }
        let Some((turn, conversation, input)) = eva.failed_message() else {
            return false;
        };
        if turn != expected_turn || conversation != expected_conversation {
            return false;
        }
        eva.draft = text_editor::Content::with_text(input);
        eva.draft
            .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
        eva.retry_draft = true;
        self.native_enter_ownership.lock().claim_held();
        true
    }

    pub(crate) fn eva_return_project_conversation(&mut self, expected_revision: u64) {
        if !self.focused || self.native_enter_ownership.lock().ime_composing() {
            return;
        }
        let Some(eva) = self.eva.as_mut().filter(|eva| {
            eva.details_open
                && eva.host.gate.admits_work_card()
                && eva.host.gate.conversation_supported()
                && !eva.dialogue_status.pending()
        }) else {
            return;
        };
        let Some(current) = eva
            .context
            .as_ref()
            .filter(|ctx| ctx.revision == expected_revision)
        else {
            return;
        };
        let Some(origin) = eva.project_switch.begin_return(current) else {
            return;
        };
        let pane = origin
            .pane_id
            .strip_prefix("pane-")
            .and_then(|id| id.parse::<usize>().ok());
        let destination = pane.and_then(|pane| {
            let task = eva
                .task_ids
                .get(&pane)
                .map(|id| task_reference(eva.host.gate.host_id(), pane, *id));
            if origin.host_id != eva.host.gate.host_id()
                || origin.project_id.as_ref() != eva.projects.get(&origin.pane_id)
                || origin.task_id != task
            {
                return None;
            }
            self.sessions.iter().position(|session| {
                session.id == pane
                    && !session.managed_remote
                    && !session.transcript_read_only()
                    && !matches!(
                        session.fg_proc_cache.as_deref(),
                        Some("ssh" | "mosh" | "telnet")
                    )
            })
        });
        let focused = destination
            .filter(|index| self.tab_of_session(*index).is_some())
            .is_some_and(|index| {
                let changing_pane = self.active != index;
                let focused = self.focus_session(index);
                if focused && changing_pane {
                    self.tabs[self.active_tab].zoomed = false;
                }
                focused
            });
        if focused {
            self.native_enter_ownership.lock().claim_held();
            self.sidebar_files_focused = false;
            self.relayout();
            self.refresh_active_context();
        } else if let Some(eva) = self.eva.as_mut() {
            eva.project_switch.unavailable();
        }
    }

    pub(crate) fn eva_closing(&self) -> bool {
        self.eva
            .as_ref()
            .is_some_and(|e| e.closing && !e.close_paused_for_work)
    }
    pub(crate) fn eva_input_owns_keys(&self) -> bool {
        !self.config_panel_open
            && (self.reference_eva_full_width()
                || (self.eva_work_card_open()
                    && self.eva.as_ref().is_some_and(|eva| eva.input_focused)))
    }
    pub(crate) fn legacy_organism_enabled(&self) -> bool {
        self.eva.is_none() && self.config.ascii_organism_enabled
    }

    pub(crate) fn eva_palette_action(
        &mut self,
        action: crate::command_palette::PaletteAction,
    ) -> iced::Task<Message> {
        use crate::command_palette::PaletteAction;
        use crate::ToastKind;
        let Some(eva) = self.eva.as_ref() else {
            self.push_toast("Enable Eva in Settings first.", ToastKind::Warning);
            return iced::Task::none();
        };
        if action == PaletteAction::EvaPauseCloud {
            self.eva_event(Event::ProviderMode(CloudMode::Local));
            let reason = self.eva.as_ref().and_then(|eva| eva.provider_notice);
            self.push_toast(
                reason.unwrap_or("Cloud pause requested."),
                if reason.is_some() {
                    ToastKind::Warning
                } else {
                    ToastKind::Info
                },
            );
            return iced::Task::none();
        }
        let revision = eva.context.as_ref().map(|context| context.revision);
        if !eva.details_open {
            self.eva_event(Event::ToggleDetails);
        }
        if let Some(eva) = self.eva.as_mut() {
            eva.attention_first = action == PaletteAction::EvaNeedsYou;
        }
        match action {
            PaletteAction::EvaAsk => {
                self.native_enter_ownership.lock().claim_held();
                iced::widget::operation::focus(iced::widget::Id::new(COMPOSER_ID))
            }
            PaletteAction::EvaExplainSelection => {
                if let Some(revision) = revision {
                    self.eva_event(Event::SelectionCapture(revision, true));
                } else {
                    self.push_toast(
                        "Open Eva in this pane before reviewing a selection.",
                        ToastKind::Warning,
                    );
                }
                iced::Task::none()
            }
            PaletteAction::EvaNeedsYou => {
                if let Some(eva) = self.eva.as_mut() {
                    eva.attention_open = true;
                }
                iced::widget::operation::snap_to(
                    iced::widget::Id::new(CARD_SCROLL_ID),
                    iced::widget::operation::RelativeOffset { x: 0.0, y: 0.0 },
                )
            }
            _ => iced::Task::none(),
        }
    }

    pub(crate) fn eva_motion_changed(&mut self) {
        let motion = match self.organism_effective_motion() {
            Some(crate::organism::Motion::Full) => "full",
            Some(crate::organism::Motion::Static) => "static",
            _ => "calm",
        };
        if let Some(eva) = self.eva.as_mut() {
            eva.appearance(eva.host.gate.skin().to_string(), motion.to_string());
        }
    }

    pub(crate) fn eva_review_failed_output(
        &mut self,
        pane: usize,
        excerpt: String,
    ) -> iced::Task<Message> {
        let pane = format!("pane-{pane}");
        let result = self
            .eva
            .as_mut()
            .ok_or("Enable Eva in Settings first.")
            .and_then(|eva| {
                if !eva.host.gate.admits_work_card() {
                    return Err("Eva must be available in this pane to review a failure.");
                }
                let Some(context) = eva
                    .context
                    .clone()
                    .filter(|context| context.pane_id == pane)
                else {
                    return Err(
                        "The source pane changed. Review the failed block again in its terminal.",
                    );
                };
                if eva.dialogue_status.pending() {
                    return Err("Finish the current Eva reply before reviewing a failure.");
                }
                if eva.selection_preview.is_some()
                    || eva.selection_review.is_some()
                    || eva.selection_approved.is_some()
                    || eva.conversation_selection_until.is_some()
                {
                    return Err(
                        "Finish or discard the current shared context before reviewing a failure.",
                    );
                }
                if jterm_core::redact::redact_secrets(&excerpt) != excerpt {
                    return Err("Choose a separate excerpt without credentials.");
                }
                let excerpt =
                    crate::review_text::visible_multiline_bounded(&excerpt, CONTEXT_EXCERPT_BYTES);
                eva.attention_first = false;
                eva.set_selection_preview(
                    context,
                    excerpt,
                    format!("{FAILED_OUTPUT_SOURCE}-{}", uuid::Uuid::new_v4()),
                    true,
                );
                Ok(eva.details_open)
            });
        match result {
            Ok(open) => {
                if !open {
                    self.eva_event(Event::ToggleDetails);
                }
                iced::widget::operation::snap_to(
                    iced::widget::Id::new(CARD_SCROLL_ID),
                    iced::widget::operation::RelativeOffset { x: 0.0, y: 0.0 },
                )
            }
            Err(reason) => {
                self.push_toast(reason, crate::ToastKind::Warning);
                iced::Task::none()
            }
        }
    }

    pub(crate) fn finish_workspace_eva(
        &mut self,
        context: shared::ContextRef,
        source: jterm_core::agent_workspace::ConversationId,
        submit: Option<String>,
        generation: u64,
        result: Result<crate::eva_workspace_materials::Proof, String>,
    ) {
        if self.workspace_selected_row().as_ref().map(|row| &row.id) != Some(&source) {
            if let Some(eva) = self
                .eva
                .as_mut()
                .filter(|eva| eva.workspace_generation == generation)
            {
                eva.discard_workspace();
            }
            return;
        }
        let Some(eva) = self.eva.as_mut().filter(|eva| {
            eva.context.as_ref() == Some(&context)
                && eva.workspace_generation == generation
                && eva.host.gate.admits_work_card()
        }) else {
            return;
        };
        eva.workspace_checking = false;
        let proof = match result {
            Ok(proof) => proof,
            Err(reason) => {
                eva.discard_workspace();
                eva.workspace_notice = Some(reason);
                return;
            }
        };
        if let Some(packet_id) = submit {
            if eva
                .workspace_review
                .as_ref()
                .is_none_or(|review| review.packet_id() != packet_id)
                || eva.workspace_source.as_ref() != Some(&proof)
                || eva.dialogue_status.pending()
                || eva.workspace_question.trim().is_empty()
            {
                eva.discard_workspace();
                return;
            }
            let Some(review) = eva
                .workspace_review
                .take()
                .filter(|review| review.ready(&context, review.packet_id(), Instant::now()))
            else {
                return;
            };
            let text = std::mem::take(&mut eva.workspace_question);
            let turn = format!("frost-{}", uuid::Uuid::new_v4());
            match review.submit(turn.clone(), text.clone()) {
                Ok(request) => {
                    eva.workspace_source = None;
                    eva.workspace_text.clear();
                    eva.workspace_turn = Some(turn.clone());
                    eva.dialogue = Some((turn.clone(), context.clone()));
                    eva.dialogue_status = DialogueStatus::PREPARING;
                    eva.dialogue_reply.clear();
                    eva.dialogue_has_private_source = true;
                    eva.dialogue_save.begin(&turn, &context, &text);
                    eva.send(request);
                }
                Err(error) => eva.workspace_notice = Some(error.to_string()),
            }
        } else {
            eva.discard_workspace();
            match shared::workspace_review::Review::begin(
                proof.packet.clone(),
                context,
                Instant::now(),
            ) {
                Ok((review, request)) => {
                    eva.workspace_text =
                        crate::eva_workspace_materials::preview_text(&proof.packet);
                    eva.workspace_source = Some(proof);
                    eva.workspace_review = Some(review);
                    eva.workspace_notice = None;
                    eva.details_open = true;
                    eva.send(request);
                }
                Err(error) => eva.workspace_notice = Some(error.to_string()),
            }
        }
    }

    pub(crate) fn eva_event(&mut self, event: Event) {
        if matches!(
            event,
            Event::Express(_)
                | Event::EndExpression
                | Event::ExpressionEscape
                | Event::ExpressionTick
        ) {
            if let Some(eva) = self.eva.as_mut() {
                match event {
                    Event::Express(expression) => {
                        let skin =
                            atlas::Skin::from_key(eva.host.gate.skin()).unwrap_or(atlas::Skin::Cat);
                        let motion = if self.organism_motion_control.system_reduced() {
                            atlas::Motion::Static
                        } else {
                            match eva.host.gate.motion() {
                                "full" => atlas::Motion::Full,
                                "static" => atlas::Motion::Static,
                                _ => atlas::Motion::Calm,
                            }
                        };
                        let motion = if (eva.host.gate.quiet() || eva.host.gate.night())
                            && motion == atlas::Motion::Full
                        {
                            atlas::Motion::Calm
                        } else {
                            motion
                        };
                        eva.expression = Some((
                            shared::expressions::Playback::new(
                                expression,
                                skin,
                                motion,
                                self.config.eva_companion_high_contrast,
                            ),
                            Instant::now(),
                        ));
                        eva.body.clear();
                        eva.deadline = None;
                    }
                    Event::EndExpression => eva.expression = None,
                    Event::ExpressionEscape => {
                        eva.cancel_key.press(true, false);
                        eva.expression = None;
                    }
                    Event::ExpressionTick => {
                        if eva
                            .expression
                            .as_ref()
                            .is_some_and(|(performance, started)| {
                                started.elapsed() >= performance.duration()
                            })
                        {
                            eva.expression = None;
                        }
                    }
                    _ => unreachable!(),
                }
            }
            return;
        }
        if matches!(event, Event::KeepOpen(_)) && self.eva_closing() {
            self.native_enter_ownership.lock().claim_held();
        }
        match event {
            Event::Submit(_) if self.native_enter_ownership.lock().ime_composing() => {}
            Event::LocatePreviousOwner
                if !self.focused || self.native_enter_ownership.lock().ime_composing() => {}
            Event::ProjectConversationStart(_)
                if !self.focused || self.native_enter_ownership.lock().ime_composing() => {}
            Event::SelectionCapture(rev, one_use) => {
                if self
                    .eva
                    .as_ref()
                    .is_some_and(|eva| eva.dialogue_status.pending())
                {
                    self.push_toast(
                        "Finish the current Eva reply before reviewing a selection.",
                        crate::ToastKind::Warning,
                    );
                    return;
                }
                let selection = self
                    .sessions
                    .get(self.active)
                    .filter(|s| {
                        !s.managed_remote
                            && !s.transcript_read_only()
                            && !s.terminal.is_alt_buffer_active()
                    })
                    .and_then(|s| {
                        s.terminal.selection.and_then(|range| {
                            s.terminal.copy_selection().map(|text| (s.id, range, text))
                        })
                    });
                if let (Some(eva), Some((pane, range, text))) = (self.eva.as_mut(), selection) {
                    if let Some(context) = eva
                        .context
                        .clone()
                        .filter(|c| c.revision == rev && c.pane_id == format!("pane-{pane}"))
                    {
                        if text.len() > CONTEXT_EXCERPT_BYTES {
                            eva.dialogue_status = DialogueStatus::new(
                                DialogueState::NeedsYou,
                                "Select a smaller excerpt of up to 4096 bytes.",
                            );
                            return;
                        }
                        if !text.is_empty() {
                            eva.set_selection_preview(
                                context,
                                text,
                                format!(
                                    "selection-{}-{}:{}-{}:{}",
                                    uuid::Uuid::new_v4(),
                                    range.anchor.0,
                                    range.anchor.1,
                                    range.active.0,
                                    range.active.1
                                ),
                                one_use,
                            );
                        }
                    }
                } else if one_use {
                    self.push_toast(
                        "Select the terminal text you want to review.",
                        crate::ToastKind::Warning,
                    );
                }
            }
            Event::PreviewPose(v) => {
                if let Some(pose) = atlas::Pose::from_key(&v) {
                    self.eva_preview_pose = pose;
                }
            }
            Event::PreviewMood(v) => {
                if let Some(mood) = atlas::Mood::ALL.into_iter().find(|m| m.key() == v) {
                    self.eva_preview_mood = mood;
                }
            }
            Event::Enabled(v) => {
                self.config.eva_companion_enabled = v;
                self.config_dirty = true;
            }
            Event::ToggleDetails => {
                if let Some(eva) = self.eva.as_mut() {
                    eva.details_open = !eva.details_open;
                    if eva.details_open {
                        eva.submission.trace.arm(Metric::Click, 1);
                        eva.submission.trace.arm(Metric::CardOpened, 1);
                    } else {
                        eva.discard_workspace();
                        eva.submission.trace.close_card();
                        eva.attention_first = false;
                    }
                    eva.input_focused = false;
                    eva.conversation_requested = None;
                    eva.attention_review = None;
                }
                self.sync_reference_inspector_geometry();
            }
            Event::AttentionToggle => {
                if let Some(eva) = self.eva.as_mut() {
                    eva.attention_open = !eva.attention_open;
                    eva.attention_review = None;
                }
            }
            Event::AttentionReview(item, revision) => {
                if self.eva_attention_current(&item, revision) {
                    if let Some(eva) = self.eva.as_mut() {
                        let already_selected = eva
                            .attention_review
                            .as_ref()
                            .is_some_and(|selected| selected.same_destination(&item));
                        eva.attention_review = (!already_selected).then_some(item);
                    }
                }
            }
            Event::Skin(v) => {
                if atlas::Skin::from_key(&v).is_some() {
                    if let Some(eva) = self.eva.as_mut() {
                        let motion = eva.host.gate.motion().to_string();
                        eva.appearance(v.clone(), motion);
                    }
                    self.config.eva_companion_skin = v;
                    self.config_dirty = true;
                }
            }
            Event::Contrast(v) => {
                if let Some(eva) = self.eva.as_ref() {
                    eva.cache.clear();
                }
                self.config.eva_companion_high_contrast = v;
                self.config_dirty = true;
            }
            _ => {
                if let Some(eva) = self.eva.as_mut() {
                    match event {
                        Event::Bind(id) => eva.bind(id),
                        Event::FollowMouse(enabled) => eva.mouse_follow.set_enabled(enabled),
                        Event::Pointer(position) => {
                            eva.mouse_follow
                                .observe(position.map(|p| (p.x as f64, p.y as f64)));
                        }
                        Event::Geometry(r) => {
                            eva.geometry = Some(Rect {
                                x: r.x as f64,
                                y: r.y as f64,
                                width: r.width as f64,
                                height: r.height as f64,
                            })
                        }
                        Event::InputIdle(g) if g == eva.input_generation => eva.input_until = None,
                        Event::Animate(g)
                            if eva.deadline.is_some_and(|(current, _)| current == g) =>
                        {
                            eva.deadline = None
                        }
                        Event::Intent(intent) => eva.send(match intent {
                            Intent::Recall => Request::Recall,
                            Intent::Follow => Request::Presence {
                                mode: shared::Presence::FollowMe,
                            },
                            Intent::Stay => Request::Presence {
                                mode: shared::Presence::StayHere,
                            },
                            Intent::Hide => Request::Presence {
                                mode: shared::Presence::Hidden,
                            },
                        }),
                        other => eva.interaction(other),
                    }
                }
            }
        }
    }
    /// Safe slot is in the existing Agent inspector, not the document/PTY. It
    /// never covers composer, IME or approval UI; uncertain geometry hides.
    /// Approved Eva handoffs open the task composer; what happened to them,
    /// and the task runtime's own state for tasks created from them, is
    /// reported back. Reports are facts, never commands to the task runtime.
    fn sync_eva_handoffs(&mut self) -> bool {
        let mut handoffs = Vec::new();
        if let Some(eva) = self.eva.as_mut() {
            while let Some(handoff) = eva.host.take_handoff() {
                handoffs.push(handoff);
            }
        }
        let mut handled = !handoffs.is_empty();
        for handoff in handoffs {
            let op = handoff.operation_id.clone();
            let outcome = self.open_eva_handoff(handoff);
            if let Some(eva) = self.eva.as_mut() {
                match outcome {
                    Ok(()) => eva.host.handoff_opened(&op),
                    Err(reason) => eva.host.handoff_unavailable(&op, reason),
                }
            }
            let (message, kind) = match outcome {
                Ok(()) => (
                    "Eva's task suggestion is in the composer. Review it before creating.",
                    crate::ToastKind::Info,
                ),
                Err("agent_tasks_disabled") => (
                    "Eva suggested an agent task, but Tasks are hidden in Settings.",
                    crate::ToastKind::Info,
                ),
                Err("task_creation_busy") => (
                    "Eva suggested an agent task; another task is still being created.",
                    crate::ToastKind::Info,
                ),
                Err(_) => (
                    "Eva suggested an agent task; your current task draft is kept.",
                    crate::ToastKind::Info,
                ),
            };
            self.push_toast(message, kind);
        }
        if let Some(op) = self.take_abandoned_eva_handoff() {
            handled = true;
            if let Some(eva) = self.eva.as_mut() {
                eva.host.handoff_closed(&op);
            }
        }
        let Some(eva) = self.eva.as_mut() else {
            return handled;
        };
        let linked: Vec<String> = eva
            .host
            .handoffs
            .linked_tasks()
            .map(str::to_owned)
            .collect();
        for id in linked {
            if let Some(task) = self
                .task_manager
                .tasks()
                .iter()
                .find(|task| task.id.to_string() == id)
            {
                eva.host.agent_task_status(
                    &id,
                    agent_state(task.status),
                    agent_validation(task.validation.status),
                );
                if let Some(progress) = self.agent_runtime.hosted_native_task_progress(task.id) {
                    eva.host.agent_task_progress(
                        &id,
                        &progress.runtime_epoch.to_string(),
                        progress.cursor.epoch.get(),
                        progress.cursor.sequence,
                    );
                }
            }
        }
        handled
    }

    /// The task runtime registered the task the user created from a handoff.
    pub(crate) fn eva_handoff_created(
        &mut self,
        operation_id: &str,
        task_id: jterm_core::agent_task::TaskId,
    ) {
        if let Some(eva) = self.eva.as_mut() {
            #[cfg(not(feature = "eva-handoff-recovery"))]
            if let Some(project) = eva
                .host
                .handoffs
                .origin(operation_id)
                .and_then(|context| context.project_id.clone())
            {
                eva.task_projects
                    .retain(|id, _| self.task_manager.get(*id).is_some());
                eva.task_projects.insert(task_id, project);
            }
            eva.host.handoff_created(operation_id, &task_id.to_string());
        }
    }

    fn eva_task_attention(&self, eva: &Eva) -> (Vec<AttentionItem>, Option<WorkspacePresentation>) {
        let Some(context) = eva
            .context
            .as_ref()
            .filter(|_| self.config.experimental_task_sidebar)
        else {
            return (Vec::new(), None);
        };
        let rows = self.workspace_task_rows();
        let items = task_attention::ordered(
            rows.iter()
                .filter_map(|(id, row)| {
                    #[cfg(feature = "eva-handoff-recovery")]
                    let project = self
                        .task_manager
                        .get(*id)
                        .and_then(|task| task.eva_handoff.as_ref())
                        .and_then(|binding| binding.project_id.as_deref());
                    #[cfg(not(feature = "eva-handoff-recovery"))]
                    let project = eva.task_projects.get(id).map(String::as_str);
                    task_attention::for_row(row, Some(context), project)
                })
                .collect(),
        );
        let preview = eva
            .attention_review
            .as_ref()
            .filter(|selected| items.iter().any(|item| item.same_destination(selected)))
            .and_then(|selected| {
                rows.iter()
                    .find(|(id, row)| *id == selected.task_id && row.id == selected.conversation)
            })
            .map(|(_, row)| row.presentation());
        (items, preview)
    }

    fn eva_attention_current(&self, item: &AttentionItem, revision: u64) -> bool {
        self.eva.as_ref().is_some_and(|eva| {
            eva.details_open
                && eva.attention_open
                && eva
                    .context
                    .as_ref()
                    .is_some_and(|context| context.revision == revision)
                && self
                    .eva_task_attention(eva)
                    .0
                    .iter()
                    .any(|row| row.same_destination(item))
        })
    }

    pub(crate) fn eva_attention_open_current(&self, item: &AttentionItem, revision: u64) -> bool {
        self.eva
            .as_ref()
            .and_then(|eva| eva.attention_review.as_ref())
            .is_some_and(|selected| selected.same_destination(item))
            && self.eva_attention_current(item, revision)
    }

    #[cfg(feature = "eva-handoff-recovery")]
    pub(crate) fn eva_handoff_binding(
        &self,
        operation_id: &str,
    ) -> Option<jterm_core::agent_task::EvaTaskBinding> {
        let context = self.eva.as_ref()?.host.handoffs.origin(operation_id)?;
        Some(jterm_core::agent_task::EvaTaskBinding {
            operation_id: operation_id.into(),
            origin_host_id: context.host_id.clone(),
            project_id: context.project_id.clone(),
            origin_revision: context.revision,
        })
    }

    /// Report whether this update still needs Eva's normal native paint.
    pub(crate) fn sync_eva(&mut self) -> bool {
        if self.eva.is_none() {
            return false;
        }
        let handoff = self.sync_eva_handoffs();
        let navigation = self.reference_layout().navigation;
        let play_area = self
            .eva
            .as_ref()
            .and_then(|eva| eva.mouse_follow.pointer())
            .and_then(|_| {
                let raw = self.reference_native_budget().raw;
                let pane = self
                    .pane_rects()
                    .into_iter()
                    .find(|pane| pane.session == self.active)?
                    .rect;
                Some(Rect {
                    x: (raw.x + pane.x) as f64,
                    y: (raw.y + pane.y) as f64,
                    width: (pane.width - crate::terminal_view::SCROLLBAR_WIDTH) as f64,
                    height: pane.height as f64,
                })
            });
        let session = self.sessions.get(self.active);
        let selecting = session.is_some_and(|s| s.terminal.has_text_selection());
        let unsafe_input = session.is_none_or(|s| {
            s.managed_remote
                || s.transcript_read_only()
                || s.terminal.is_alt_buffer_active()
                || s.terminal.is_mouse_enabled()
                || !s.terminal.preedit_text.is_empty()
        });
        let pointer = self.terminal_mouse_gestures.iter().any(Option::is_some)
            || self.dragging_tab.is_some()
            || self.pane_drag.is_some()
            || self.dragging_divider.is_some()
            || self.sidebar_resize.is_some();
        let eligible = self.focused
            && self.eva_body_input_unblocked()
            && !unsafe_input
            && !selecting
            && !pointer
            && !self.agent.is_open
            && !self.ai_chats.is_open
            && self.agent.session.is_none()
            && !jterm_core::reference_conversation::fixture_enabled();

        let reduced = self.organism_motion_control.system_reduced();
        let viewport = Rect {
            x: 0.,
            y: 0.,
            width: self.win_size.width.max(1.) as f64,
            height: self.win_size.height.max(1.) as f64,
        };
        // The default-closed inspector cannot be the only home for a default-on
        // companion. Its one measured canvas lives below the navigation list.
        let slot_size = navigation.and_then(|r| navigation_slot(r.width, r.height));
        let running = session
            .filter(|s| {
                !s.managed_remote
                    && !s.transcript_read_only()
                    && !matches!(s.fg_proc_cache.as_deref(), Some("ssh" | "mosh" | "telnet"))
            })
            .map(|s| (s.id, s.terminal.is_command_running()));
        let eva = self.eva.as_mut().unwrap();
        if eva.closed {
            return handoff;
        }
        let advanced = eva.advance();
        if eva.closing {
            eva.body.clear();
            eva.deadline = None;
            eva.slot_size = None;
            eva.walking = None;
            eva.mouse_follow.observe(None);
            return true;
        }
        self.config.eva_companion_skin = eva.host.gate.skin().to_string();
        let skin = atlas::Skin::from_key(eva.host.gate.skin()).unwrap_or(atlas::Skin::Cat);
        self.config.ascii_organism_motion = Some(match eva.host.gate.motion() {
            "full" => crate::organism::Motion::Full,
            "static" => crate::organism::Motion::Static,
            _ => crate::organism::Motion::Calm,
        });
        let mut motion = match eva.host.gate.motion() {
            "full" => atlas::Motion::Full,
            "static" => atlas::Motion::Static,
            _ => atlas::Motion::Calm,
        };
        if (eva.host.gate.quiet() || eva.host.gate.night()) && motion == atlas::Motion::Full {
            motion = atlas::Motion::Calm;
        }
        if let Some((playback, _)) = eva.expression.as_mut() {
            playback.restrict_motion(if reduced {
                atlas::Motion::Static
            } else {
                motion
            });
        }
        let mut task_observation = None;
        if running != eva.running_task {
            if let Some((id, true)) = running {
                eva.task_revision = eva.task_revision.saturating_add(1);
                if eva.task_active.insert(id) {
                    eva.task_ids.insert(id, eva.task_revision);
                }
                let task = *eva.task_ids.entry(id).or_insert(eva.task_revision);
                task_observation = Some(Request::TaskObservation {
                    task_id: task_reference(eva.host.gate.host_id(), id, task),
                    context_revision: eva.task_revision,
                    status: shared::TaskStatus::Running,
                });
            }
            eva.running_task = running;
        }
        eva.sync_context(running.map(|(id, _)| id));
        let plan_changed = eva.plans.sync(
            &mut eva.host,
            eva.context.as_ref(),
            Instant::now(),
            eva.details_open,
        );
        // Re-admission clears the daemon's context. The new task context must
        // reach it before the first fact; otherwise that fact is rejected and
        // the unchanged local running-task cache would prevent a retry.
        if let Some(observation) = task_observation {
            eva.send(observation);
        }
        let input = eva.input_until.is_some_and(|until| Instant::now() < until) || unsafe_input;
        if !self.focused {
            eva.mouse_follow.observe(None);
        }
        let now = Instant::now();
        let walk = play_area
            .filter(|area| {
                eligible && !input && eva.expression.is_none() && viewport.contains(*area)
            })
            .and_then(|area| {
                let motion = if reduced {
                    atlas::Motion::Static
                } else {
                    motion
                };
                let actor = eva.mouse_follow.step(now, area, (116., 78.), motion)?;
                Some((area, actor))
            });
        if walk.is_none() {
            eva.mouse_follow.park();
        }
        let safe = eligible && !input && (walk.is_some() || slot_size.is_some());
        // Reserve layout while an inspector field owns input. Painting and
        // offered geometry remain gated by `safe`; typing must not remove the
        // canvas and replace the focused field's retained widget state.
        let slot_changed = eva.slot_size != slot_size;
        eva.slot_size = slot_size;
        let slot = eva.geometry.filter(|r| {
            slot_size.is_some_and(|(w, h)| {
                (r.width - w as f64).abs() < 1. && (r.height - h as f64).abs() < 1.
            }) && navigation.is_some_and(|n| {
                Rect {
                    x: n.x as f64,
                    y: n.y as f64,
                    width: n.width as f64,
                    height: n.height as f64,
                }
                .contains(*r)
            })
        });
        // Advertise the fixed pane, keeping pointer coordinates local.
        let slot = walk.map(|(area, _)| area).or(slot);
        let candidates = if safe {
            slot.into_iter().collect::<Vec<_>>()
        } else {
            vec![]
        };
        let metadata = (
            self.focused,
            input,
            selecting,
            safe,
            slot.unwrap_or(viewport),
        );
        // No content enters IPC: only geometry, focus and booleans.
        if eva.metadata != Some(metadata) {
            eva.send(Request::Focus {
                focused: self.focused,
            });
            eva.send(Request::Input {
                active: input || !eligible,
                selecting,
            });
            eva.send(Request::Geometry {
                revision: eva.generation,
                viewport,
                candidates: candidates.clone(),
                exclusions: vec![],
            });
            eva.metadata = Some(metadata);
        }
        // Use the actual offered slot for the small candidate. Do not let
        // a stale small measurement admit a larger frame during a resize.
        let grid = if walk.is_some() {
            BodyGrid::Compact
        } else {
            navigation_grid(slot_size)
        };
        let small = if let Some((_, actor)) = walk {
            (actor.width, actor.height)
        } else if grid == BodyGrid::Mini {
            (f64::from(MINI_SLOT.0), f64::from(MINI_SLOT.1))
        } else {
            (120., 121.)
        };
        eva.placement = shared::choose(viewport, &candidates, &[], (240., 242.), small);
        let visible = eva.expression.is_none()
            && eva.registration.is_some()
            && eva.host.gate.token().is_some()
            && !matches!(eva.placement, Placement::Hidden);
        let known_pose = atlas::Pose::from_key(eva.host.gate.pose());
        let work_pose = eva.host.gate.work_pose();
        let pose = known_pose.unwrap_or(atlas::Pose::Idle);
        let pose_clock_key = known_pose.map(|pose| (pose, work_pose));
        if eva.last_pose != pose_clock_key || (visible && eva.body.frame().is_none()) {
            eva.last_pose = pose_clock_key;
            eva.action_started = Instant::now();
            eva.deadline = None;
        }
        let mut request = atlas::Request::new(skin, pose);
        request.visible = visible && known_pose.is_some();
        request.motion = motion;
        request.reduced_motion = reduced;
        request.elapsed_ms = eva
            .action_started
            .elapsed()
            .as_millis()
            .min(u64::MAX as u128) as u64;
        let previous_glyph_revision = eva.body.glyph_revision();
        let frame_changed =
            eva.body
                .update_grid(request, work_pose, grid, eva.host.gate.local_calm_idle());

        if eva.body.glyph_revision() != previous_glyph_revision {
            eva.cache.clear();
        }
        let next = eva.body.frame().and_then(|f| f.next_frame_in_ms).map(|ms| {
            eva.action_started + Duration::from_millis(request.elapsed_ms.saturating_add(ms))
        });
        let previous = eva.walking;
        eva.walking = walk
            .filter(|_| eva.body.frame().is_some())
            .map(|(_, actor)| actor);
        let next = next
            .into_iter()
            .chain(eva.walking.and_then(|_| eva.mouse_follow.deadline()))
            .min();
        if eva.deadline.map(|(_, at)| at) != next {
            eva.animation_generation = eva.animation_generation.wrapping_add(1);
            eva.deadline = next.map(|at| (eva.animation_generation, at));
        }
        handoff
            || advanced
            || plan_changed
            || slot_changed
            || previous != eva.walking
            || frame_changed
            || eva.needs_native_draw()
    }
    fn eva_glyphs<'a>(
        &'a self,
        eva: &'a Eva,
        width: f32,
        height: f32,
        walking: bool,
    ) -> Element<'a, Message> {
        canvas::Canvas::new(Glyphs {
            frame: eva
                .body
                .frame()
                .filter(|_| walking == eva.walking.is_some()),
            walking,
            submission: Some(&eva.submission),
            serial: eva.generation,
            cache: &eva.cache,
            skin: atlas::Skin::from_key(&self.config.eva_companion_skin)
                .unwrap_or(atlas::Skin::Cat),
            contrast: self.config.eva_companion_high_contrast,
            dim: eva.host.gate.quiet() || eva.host.gate.night(),
            trace_body: eva.submission.trace.enabled().then(|| {
                let motion = if eva.host.gate.motion() == "static"
                    || self.organism_motion_control.system_reduced()
                {
                    Motion::Static
                } else {
                    Motion::Animated
                };
                let pose = atlas::Pose::from_key(eva.host.gate.pose()).unwrap_or(atlas::Pose::Idle);
                (motion, pose.key())
            }),
        })
        .width(width)
        .height(height)
        .into()
    }

    pub(crate) fn eva_navigation_avatar(&self) -> Element<'_, Message> {
        let Some(eva) = self.eva.as_ref() else {
            return iced::widget::Space::new().height(0).into();
        };
        let mut avatar = column![].spacing(6);
        if let Some((width, height)) = eva.slot_size {
            // The unpainted slot can establish geometry before residence is granted.
            // Only the authorized cached frame paints; it is never an offline fallback.
            avatar = avatar.push(self.eva_glyphs(eva, width, height, false));
            avatar = avatar.push(
                text(
                    eva.body
                        .frame()
                        .map_or(" ", shared::expressions::display_label),
                )
                .size(11),
            );
        }
        // Transient glyph/error children stay inside fixed parent positions;
        // neither an admission change nor a hidden body may reset Ask Eva.
        container(avatar).padding([8, 0]).width(Length::Fill).into()
    }
    fn eva_expression_stage(&self) -> Option<Element<'_, Message>> {
        let eva = self.eva.as_ref()?;
        let (performance, started) = eva.expression.as_ref()?;
        let available_width = (self.win_size.width - 32.0).max(0.0);
        let available_height = (self.win_size.height - 72.0).max(0.0);
        let frame = performance.frame_for(started.elapsed(), available_width, available_height)?;
        let background = Color::from_rgb8(
            frame.background[0],
            frame.background[1],
            frame.background[2],
        );
        let size = (available_width / (frame.cols() as f32 * 0.62))
            .min(available_height / (frame.height() as f32 * 1.2))
            .max(0.01);
        let stage = container(
            column![
                button(text("Close · Esc")).on_press(Message::Eva(Event::EndExpression)),
                container(column(frame.rows().map(|runs| {
                    iced::widget::rich_text::<(), Message, iced::Theme, iced::Renderer>(
                        runs.map(|(run, color)| {
                            iced::widget::span(run.to_owned())
                                .color(Color::from_rgb8(color[0], color[1], color[2]))
                        })
                        .collect::<Vec<_>>(),
                    )
                    .font(self.mono)
                    .size(size)
                    .line_height(iced::widget::text::LineHeight::Relative(1.2))
                    .wrapping(iced::widget::text::Wrapping::None)
                    .into()
                })))
                .center(Length::Fill)
            ]
            .padding(16)
            .width(Length::Fill)
            .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| container::Style::default().background(background));
        Some(iced::widget::opaque(iced::widget::stack![
            stage,
            canvas::Canvas::new(ExpressionInput)
                .width(Length::Fill)
                .height(Length::Fill)
        ]))
    }

    pub(crate) fn eva_card(&self) -> Element<'_, Message> {
        let Some(eva) = self.eva.as_ref() else {
            return iced::widget::Space::new().height(0).into();
        };
        let context_revision = eva.context.as_ref().map_or(0, |c| c.revision);
        let turn = eva
            .dialogue
            .as_ref()
            .map_or(String::new(), |(id, _)| id.clone());
        let notice = eva.host.notices.latest();
        let mut card = column![row![
            text(if notice.is_some() { "Eva •" } else { "Eva" })
                .size(12)
                .width(Length::Fill),
            companion_button(text(if eva.details_open {
                "Close"
            } else {
                "Open work card"
            }))
            .on_press(Message::Eva(Event::ToggleDetails))
        ]
        .align_y(iced::Alignment::Center),]
        .spacing(6);
        card = card.push(
            row(shared::expressions::Expression::ALL
                .into_iter()
                .map(|expression| {
                    companion_button(text(expression.label()))
                        .on_press(Message::Eva(Event::Express(expression)))
                        .into()
                }))
            .spacing(5)
            .wrap(),
        );
        let owner = eva.host.owner_diagnostics();
        if let Some(owner) = owner {
            card = card.push(text(owner.status()).size(11));
        }
        if !eva.details_open {
            return container(card).padding(12).width(Length::Fill).into();
        }
        if let Some(review) = eva.workspace_review.as_ref() {
            let ready = eva
                .context
                .as_ref()
                .is_some_and(|context| review.ready(context, review.packet_id(), Instant::now()));
            card = card
                .push(text("Review saved project materials").size(13))
                .push(scrollable(text(&eva.workspace_text).size(12)).height(Length::Fixed(260.0)))
                .push(
                    text_input("Question about these materials", &eva.workspace_question)
                        .on_input_maybe((!eva.workspace_checking).then_some(|text| {
                            Message::Eva(Event::WorkspaceQuestion(
                                review.packet_id().to_owned(),
                                text,
                            ))
                        })),
                )
                .push(
                    row![
                        companion_button(text("Send reviewed materials")).on_press_maybe(
                            (ready
                                && !eva.workspace_checking
                                && !eva.workspace_question.trim().is_empty()
                                && !eva.dialogue_status.pending())
                            .then_some(Message::Eva(Event::WorkspaceSend(
                                review.packet_id().to_owned()
                            )))
                        ),
                        companion_button(text("Cancel material review")).on_press(Message::Eva(
                            Event::WorkspaceCancel(review.packet_id().to_owned())
                        ))
                    ]
                    .spacing(4)
                    .wrap(),
                );
        }
        if let Some(notice) = &eva.workspace_notice {
            card = card.push(text(notice).size(12));
        }
        let mut controls = column![].spacing(6);
        if let Some(owner) = owner {
            controls = controls.push(
                companion_button(text(if eva.owner_diagnostics_open {
                    "Hide previous window details"
                } else {
                    "Previous Eva window"
                }))
                .on_press(Message::Eva(Event::OwnerDiagnosticsToggle)),
            );
            if eva.owner_diagnostics_open {
                if let Some(location) = owner.location_text() {
                    controls = controls.push(text(location).size(11));
                }
                if owner.locator_available() {
                    controls = controls.push(
                        companion_button(text("Locate previous window")).on_press_maybe(
                            owner
                                .can_locate()
                                .then_some(Message::Eva(Event::LocatePreviousOwner)),
                        ),
                    );
                }
            }
        }
        if let Some(error) = eva.host.gate.operation_error() {
            controls = controls.push(text(error.to_string()).size(11));
        }
        card = card.push(controls.push(self.eva_controls()));
        let conversation_supported = eva.host.gate.conversation_supported();
        let reuse_selection = eva
            .conversation_selection_until
            .is_some_and(|expires| expires > Instant::now());
        let mut selection_controls =
            Self::eva_selection_controls(eva, conversation_supported, reuse_selection);
        let failure_review = eva
            .selection_preview
            .as_ref()
            .is_some_and(|(_, _, source)| is_failed_output(source))
            || eva
                .selection_approved
                .as_ref()
                .is_some_and(|source| is_failed_output(&source.source_event_id));
        if failure_review {
            if let Some(section) = selection_controls.take() {
                card = card.push(section);
            }
        }
        let mut attention = (self.config.experimental_task_sidebar && eva.context.is_some())
            .then(|| self.eva_attention_section(eva, context_revision));
        if eva.attention_first {
            if let Some(section) = attention.take() {
                card = card.push(section);
            }
        }
        if let Some(view) = eva
            .host
            .provider_card
            .view()
            .filter(|view| view.mode != CloudMode::Local && view.models.len() > 1)
        {
            let options: Vec<_> = view
                .models
                .iter()
                .map(|model| (model.role, work_card::model_label(model)))
                .collect();
            let selected = options
                .iter()
                .find(|(role, _)| *role == eva.model_role)
                .map(|(_, label)| label.clone());
            card = card
                .push(text("Model for this message").size(11))
                .push(pick_list(
                    options
                        .iter()
                        .map(|(_, label)| label.clone())
                        .collect::<Vec<_>>(),
                    selected,
                    move |label| {
                        let role = options
                            .iter()
                            .find(|(_, option)| *option == label)
                            .map_or(ModelRole::Work, |(role, _)| *role);
                        Message::Eva(Event::ModelRole(role))
                    },
                ));
        }
        let enter_sends = self.config.ai_chat_send_on_enter;
        let preedit = self.native_enter_ownership.lock().ime_composing();
        let palette_owns_keys = self.palette.is_open;
        if let Some(status) = eva.project_switch.status() {
            card = card.push(text(status).size(11));
        }
        if conversation_supported
            && eva
                .context
                .as_ref()
                .is_some_and(|context| eva.project_switch.previous(context).is_some())
        {
            let ready = !preedit && !palette_owns_keys && !eva.dialogue_status.pending();
            card = card
                .push(
                    companion_button(text("Return to the original Eva conversation"))
                        .on_press_maybe(ready.then_some(Message::Eva(
                            Event::ProjectConversationReturn(context_revision),
                        ))),
                )
                .push(
                    companion_button(text("Start a new Eva conversation here")).on_press_maybe(
                        ready.then_some(Message::Eva(Event::ProjectConversationStart(
                            context_revision,
                        ))),
                    ),
                );
        }
        card = card
            .push(
                self.eva_trace_widget(
                    text_editor(&eva.draft)
                        .id(iced::widget::Id::new(COMPOSER_ID))
                        .placeholder(if enter_sends {
                            "Ask Eva · Enter to send"
                        } else {
                            "Ask Eva · Ctrl+Enter to send"
                        })
                        .size(12)
                        .height(68.0)
                        .on_action(move |action| {
                            Message::Eva(Event::DraftAction(action, context_revision))
                        })
                        .key_binding(move |key| {
                            if palette_owns_keys
                                || preedit
                                    && matches!(
                                        key.key,
                                        iced::keyboard::Key::Named(
                                            iced::keyboard::key::Named::Enter
                                                | iced::keyboard::key::Named::Escape
                                        )
                                    )
                            {
                                None
                            } else if crate::ai_chats::composer_submit_key(&key, enter_sends) {
                                Some(text_editor::Binding::Custom(Message::Eva(Event::Submit(
                                    context_revision,
                                ))))
                            } else if matches!(key.status, text_editor::Status::Focused { .. })
                                && key.key
                                    == iced::keyboard::Key::Named(
                                        iced::keyboard::key::Named::Escape,
                                    )
                                && key.modifiers.is_empty()
                            {
                                Some(text_editor::Binding::Custom(Message::Eva(Event::CloseCard)))
                            } else {
                                text_editor::Binding::from_key_press(key)
                            }
                        }),
                    Metric::CardOpened,
                    1,
                ),
            )
            .push(
                row![
                    companion_button(text(if eva.selection_approved.is_some() {
                        "Send and analyse"
                    } else {
                        "Send to Eva"
                    }))
                    .on_press_maybe(
                        (!eva.dialogue_status.pending() && !eva.draft.text().trim().is_empty())
                            .then_some(Message::Eva(Event::Submit(context_revision)))
                    ),
                    companion_button(text("Cancel reply")).on_press_maybe(
                        eva.dialogue_status
                            .pending()
                            .then_some(Message::Eva(Event::CancelDialogue(turn.clone())))
                    )
                ]
                .spacing(4),
            )
            .push(self.eva_trace_widget(
                text(eva.dialogue_status.text).size(11),
                Metric::Cancel,
                u64::from(eva.dialogue_status.state == DialogueState::Cancelled),
            ));
        if !preedit && !palette_owns_keys && eva.can_fill_retry_draft() {
            if let Some((turn, conversation, _)) = eva.failed_message() {
                card = card.push(
                    companion_button(text("Edit and resend")).on_press(Message::Eva(
                        Event::EditAndResend(
                            turn.to_owned(),
                            context_revision,
                            conversation.to_owned(),
                        ),
                    )),
                );
            }
        }
        if let Some(context) = &eva.context {
            if let Some(project) = &context.project_id {
                card = card.push(text(format!("Project · {project}")).size(11));
            }
            if context.task_id.is_some() {
                card = card.push(text("Current task").size(11));
            }
            if conversation_supported {
                use shared::ConversationAction::*;
                let (label, action) = if eva.conversation_paused {
                    ("Resume earlier messages", Resume)
                } else {
                    ("Pause earlier messages", Pause)
                };
                let control =
                    |action| Message::Eva(Event::ConversationControl(action, context_revision));
                card = card.push(
                    row![
                        companion_button(text("New conversation")).on_press(control(New)),
                        companion_button(text(label)).on_press(control(action)),
                        companion_button(text("Clear earlier messages")).on_press(control(Clear)),
                    ]
                    .spacing(4)
                    .wrap(),
                );
                if reuse_selection {
                    card = card
                        .push(text("Selected text is included in follow-up messages.").size(11));
                }
                if reuse_selection || eva.conversation_selection_pending {
                    card = card.push(
                        companion_button(text("Stop sharing selected text"))
                            .on_press(control(RevokeSelection)),
                    );
                }
            }
            let active = eva
                .memory_retrieval_until
                .is_some_and(|until| until > Instant::now());
            let allowed = [
                (
                    "Current task",
                    context.task_id.clone().map(shared::MemoryScope::Task),
                ),
                (
                    "Current project",
                    context.project_id.clone().map(shared::MemoryScope::Project),
                ),
                ("Global", Some(shared::MemoryScope::Global)),
            ];
            let mut scopes = row![].spacing(5);
            for (label, scope) in allowed
                .into_iter()
                .filter_map(|(label, scope)| scope.map(|scope| (label, scope)))
            {
                let selected = active && eva.memory_retrieval.contains(&scope);
                scopes = scopes.push(checkbox(selected).label(label).text_size(11).on_toggle(
                    move |selected| {
                        Message::Eva(Event::MemoryRetrievalToggle(
                            scope.clone(),
                            selected,
                            context_revision,
                        ))
                    },
                ));
            }
            card = card
                .push(text("Reuse approved memories for 30 minutes").size(11))
                .push(scopes.wrap())
                .push(
                    companion_button(text("Pause memory retrieval"))
                        .on_press_maybe((active && !eva.memory_retrieval.is_empty()).then_some(
                            Message::Eva(Event::MemoryRetrievalPause(context_revision)),
                        )),
                );
        }
        if eva.host.gate.conversation_transfer_supported() && eva.context.is_some() {
            card = card.push(
                companion_button(text(if eva.conversation_transfer_open {
                    "Close conversation transfer"
                } else {
                    "Continue in another window"
                }))
                .on_press(Message::Eva(Event::ConversationTransferToggle)),
            );
            if eva.conversation_transfer_open {
                let transfer = &eva.conversation_transfer;
                card = card
                    .push(text("Use the same project ID in both windows. Set a project in Eva settings.").size(11))
                    .push(text("Selection and memory permissions stay with the original source.").size(11))
                    .push(companion_button(text("Create one-use code")).on_press_maybe(
                        (!eva.dialogue_status.pending()).then_some(Message::Eva(Event::ConversationTransferExport(context_revision))),
                    ));
                if let Some(code) = transfer.code() {
                    card = card.push(
                        row![
                            companion_button(text("Copy code"))
                                .on_press(Message::ReferenceCopy(code.to_owned())),
                            companion_button(text("Revoke code")).on_press(Message::Eva(
                                Event::ConversationTransferRevoke(context_revision)
                            )),
                        ]
                        .spacing(4)
                        .wrap(),
                    );
                }
                card = card
                    .push(
                        text_input("Paste a code", transfer.input())
                            .secure(true)
                            .on_input(|input| {
                                Message::Eva(Event::ConversationTransferInput(input))
                            }),
                    )
                    .push(companion_button(text("Continue here")).on_press_maybe(
                        (transfer.can_import() && !eva.dialogue_status.pending()).then_some(
                            Message::Eva(Event::ConversationTransferImport(context_revision)),
                        ),
                    ));
                if !transfer.status().is_empty() {
                    card = card.push(text(transfer.status()).size(11));
                }
            }
        }
        if let Some(view) = eva.host.provider_card.view() {
            card = card.push(
                companion_button(text(if eva.provider_open {
                    "Close model settings"
                } else {
                    "Model and connection"
                }))
                .on_press(Message::Eva(Event::ProviderToggle)),
            );
            if eva.provider_open {
                card = card.push(text(work_card::provider_summary(view)).size(11));
                let modes: Vec<_> = [CloudMode::Local, CloudMode::OnDemand, CloudMode::Limited]
                    .into_iter()
                    .filter(|mode| *mode <= view.maximum_mode)
                    .collect();
                card = card.push(pick_list(
                    modes
                        .iter()
                        .map(|mode| work_card::mode_label(*mode))
                        .collect::<Vec<_>>(),
                    Some(work_card::mode_label(view.mode)),
                    move |label| {
                        let mode = modes
                            .iter()
                            .find(|mode| work_card::mode_label(**mode) == label)
                            .copied()
                            .unwrap_or(CloudMode::Local);
                        Message::Eva(Event::ProviderMode(mode))
                    },
                ));
                card = card.push(
                    companion_button(text("Check credential locally"))
                        .on_press(Message::Eva(Event::ProviderCheck(false))),
                );
                let checking = eva.host.provider_card.test().is_some_and(|result| {
                    result.phase == shared::provider::ConnectionPhase::Checking
                });
                let cap = view.connection_test_limit_micro_usd as f64 / 1_000_000.;
                card = card.push(
                    companion_button(text(format!("Test cloud connection · up to ${cap:.2}")))
                        .on_press_maybe(
                            (!checking && view.mode != CloudMode::Local)
                                .then_some(Message::Eva(Event::ProviderCheck(true))),
                        ),
                );
                if let Some(result) = eva.host.provider_card.test() {
                    card = card.push(text(work_card::connection_summary(result)).size(11));
                }
                if let Some(notice) = eva.provider_notice {
                    card = card.push(text(notice).size(11));
                }
            }
        }
        let can_select = self.sessions.get(self.active).is_some_and(|s| {
            !eva.dialogue_status.pending()
                && !s.managed_remote
                && !s.transcript_read_only()
                && !s.terminal.is_alt_buffer_active()
                && s.terminal.has_text_selection()
        });
        card = card.push(
            companion_button(text("Preview current selection (local only)")).on_press_maybe(
                can_select.then_some(Message::Eva(Event::SelectionCapture(
                    context_revision,
                    false,
                ))),
            ),
        );
        if let Some(section) = selection_controls {
            card = card.push(section);
        }
        // Proactive notice (negotiated only). Its offer is a label; nothing here runs it.
        if let Some(notice) = notice {
            card = card.push(text(shared::notice::card_text(notice)).size(12));
            card = card.push(
                row![
                    companion_button(text("Acknowledge notice"))
                        .on_press(Message::Eva(Event::NoticeSeen(notice.notice_id.clone()))),
                    companion_button(text("Dismiss notice"))
                        .on_press(Message::Eva(Event::NoticeDismiss(notice.notice_id.clone()))),
                ]
                .spacing(6),
            );
        }
        if shared::plan_work_card::PlanWorkCard::enabled(&eva.host) {
            if let Some(context) = eva.context.as_ref() {
                card = card
                    .push(
                        text(format!(
                            "Current pane project: {}",
                            context.project_id.as_deref().unwrap_or("none")
                        ))
                        .size(11),
                    )
                    .push(text("Plan project ID").size(11))
                    .push(
                        text_input("", &eva.project_draft)
                            .on_input(|value| Message::Eva(Event::ProjectDraft(value))),
                    )
                    .push(
                        companion_button(text("Assign named project")).on_press_maybe(
                            (!eva.project_draft.trim().is_empty())
                                .then_some(Message::Eva(Event::ProjectAssign(context.revision))),
                        ),
                    );
                if let Some(plans) = eva.plans.element(context, eva.dialogue_status.pending()) {
                    card = card.push(plans);
                }
            }
        }
        if let Some(proposal) = eva.host.proposals.latest() {
            let plan_bound = eva.plans.manages_proposal(&proposal.proposal_id)
                || eva.host.proposals.is_plan_bound(&proposal.proposal_id);
            card = card.push(text(shared::proposal::card_text(proposal)).size(12));
            if plan_bound {
                card =
                    card.push(text("Use the bound plan node to approve this suggestion.").size(11));
            }
            card = card.push(
                row![
                    companion_button(text("Approve")).on_press_maybe((!plan_bound).then_some(
                        Message::Eva(Event::ProposalApprove(proposal.proposal_id.clone()))
                    )),
                    companion_button(text("Decline")).on_press(Message::Eva(
                        Event::ProposalDecline(proposal.proposal_id.clone())
                    )),
                ]
                .spacing(6),
            );
        }
        let can_watch = eva.host.gate.proposals_supported()
            && eva.context.as_ref().is_some_and(|c| c.task_id.is_some());
        card = card.push(
            companion_button(text("Tell me when this task finishes"))
                .on_press_maybe(can_watch.then_some(Message::Eva(Event::WatchTask))),
        );
        for goal in eva.host.proposals.goals() {
            card = card.push(
                row![
                    text(shared::proposal::goal_line(goal))
                        .size(12)
                        .width(Length::Fill),
                    companion_button(text("Stop"))
                        .on_press(Message::Eva(Event::GoalStop(goal.goal_id.clone()))),
                ]
                .spacing(6)
                .align_y(iced::Alignment::Center),
            );
        }
        if !eva.host.proposals.status().is_empty() {
            card = card.push(text(eva.host.proposals.status().to_owned()).size(11));
        }
        if let Some(view) = eva
            .context
            .as_ref()
            .and_then(|context| eva.host.proactivity(context))
        {
            use shared::{ProactivityAction::*, ProactivityStatus::*};
            card = card.push(
                companion_button(text(if eva.proactivity_open {
                    "Close suggestions"
                } else {
                    "Eva suggestions"
                }))
                .on_press(Message::Eva(Event::ProactivityToggle)),
            );
            if eva.proactivity_open {
                let available = !matches!(view.status, DesktopUnusable | StaleContext);
                let (label, action) = if view.focus_remaining_ms.is_some() {
                    ("End focus", EndFocus)
                } else {
                    ("Focus for two hours", FocusTwoHours)
                };
                card = card.push(companion_button(text(label)).on_press_maybe(
                    available.then_some(Message::Eva(Event::ProactivityControl(
                        action,
                        context_revision,
                    ))),
                ));
                let (label, action) = if view.task_remaining_ms.is_some() {
                    ("Resume suggestions for this task", ResumeTask)
                } else {
                    ("Pause suggestions for this task", PauseTask)
                };
                card = card.push(companion_button(text(label)).on_press_maybe(
                    (available && view.task_available).then_some(Message::Eva(
                        Event::ProactivityControl(action, context_revision),
                    )),
                ));
                if view.status == LimitReached {
                    card = card.push(text("Resume suggestions for another task first.").size(11));
                }
            }
        }
        if let Some(section) = attention {
            card = card.push(section);
        }
        let reply_in_scope = !eva.dialogue_reply.is_empty()
            && eva.dialogue.as_ref().is_some_and(|(_, origin)| {
                eva.context
                    .as_ref()
                    .is_some_and(|context| draft_scope(context) == draft_scope(origin))
            });
        if reply_in_scope || !eva.earlier_replies.is_empty() {
            let mut replies = column![].spacing(8);
            for (turn, reply) in &eva.earlier_replies {
                replies = replies.push(eva_reply_body(eva, turn, reply));
            }
            if reply_in_scope {
                replies = replies.push(eva_reply_body(eva, &turn, &eva.dialogue_reply));
            }
            if reply_in_scope && !eva.earlier_replies.is_empty() {
                card = card.push(
                    companion_button(text("Go to latest reply"))
                        .on_press(Message::Eva(Event::ReplyLatest)),
                );
            }
            card = card.push(
                scrollable(replies)
                    .id(iced::widget::Id::new(REPLY_READER_ID))
                    .height(170.0),
            );
        }
        if let Some((count, entries, compacted)) = eva
            .conversation_history
            .as_ref()
            .filter(|(count, _, compacted)| *count > 0 || !compacted.is_empty())
        {
            if !compacted.is_empty() {
                card = card.push(
                    text(format!("Earlier exchanges compacted: {}", compacted.len())).size(11),
                );
            }
            if entries.is_empty() && compacted.is_empty() {
                card = card.push(text(format!("Earlier exchanges used: {count}")).size(11));
            } else {
                let label = if eva.conversation_history_expanded {
                    "Hide earlier exchanges used"
                } else {
                    "Show earlier exchanges used"
                };
                card = card.push(
                    companion_button(text(format!("{label} ({})", count + compacted.len())))
                        .on_press(Message::Eva(Event::HistorySourcesToggle(
                            turn.clone(),
                            context_revision,
                        ))),
                );
                if eva.conversation_history_expanded {
                    let mut sources = column![].spacing(4);
                    for id in compacted {
                        sources = sources
                            .push(text("Compacted exchange").size(11))
                            .push(text(id.as_str()).size(11));
                    }
                    for (index, entry) in entries.iter().enumerate() {
                        sources = sources
                            .push(text(format!("Exchange {}", index + 1)).size(12))
                            .push(text("You").size(11))
                            .push(
                                text(entry.user.as_str())
                                    .size(11)
                                    .wrapping(text::Wrapping::WordOrGlyph),
                            )
                            .push(text("Eva").size(11))
                            .push(
                                text(entry.assistant.as_str())
                                    .size(11)
                                    .wrapping(text::Wrapping::WordOrGlyph),
                            );
                    }
                    card = card.push(scrollable(sources).height(140.0));
                }
            }
        }
        if reply_in_scope {
            card = card.push(
                companion_button(text("Acknowledge displayed reply"))
                    .on_press(Message::Eva(Event::ReplySeen(turn.clone()))),
            );
        }
        card = card.push(companion_button(text("Eva settings / memory")).on_press(
            Message::ReferenceCommand(crate::keybindings::Command::ConfigOpen),
        ));
        crate::agent_task_ui::report_input_focus(
            scrollable(container(card).padding(12).width(Length::Fill))
                .id(iced::widget::Id::new(CARD_SCROLL_ID))
                .height((self.win_size.height * 0.65).clamp(180.0, 660.0)),
            eva.input_focused,
            |v| Message::Eva(Event::InputFocus(v)),
        )
    }
    fn eva_selection_controls(
        eva: &Eva,
        conversation_supported: bool,
        reuse_selection: bool,
    ) -> Option<Element<'_, Message>> {
        if eva.selection_preview.is_none()
            && eva.selection_review.is_none()
            && eva.selection_approved.is_none()
            && !(reuse_selection && eva.conversation_source.is_some())
        {
            return None;
        }
        let mut section = column![].spacing(6);
        if let Some((origin, selected, source)) = &eva.selection_preview {
            section = section
                .push(
                    text(if is_failed_output(source) {
                        format!("Failed command excerpt · {} bytes", selected.len())
                    } else {
                        format!(
                            "Local snapshot · {} · range/source {} · {} bytes",
                            origin.pane_id,
                            source,
                            selected.len(),
                        )
                    })
                    .size(11),
                )
                .push(scrollable(text(selected.clone()).size(12)).height(90));
            if eva.selection_review.is_none() || !is_failed_output(source) {
                section = section.push(
                    companion_button(text("Request review of this exact snapshot")).on_press(
                        Message::Eva(Event::SelectionReview(origin.revision, source.clone())),
                    ),
                );
            }
        }
        if let Some(evidence) = &eva.selection_review {
            section = section.push(companion_button(text("Share once")).on_press(Message::Eva(
                Event::SelectionApprove(
                    evidence.consent_id.clone(),
                    evidence.context.revision,
                    false,
                ),
            )));
            if conversation_supported && !eva.conversation_paused && !eva.selection_once {
                section = section.push(
                    companion_button(text("Use in this conversation for 30 minutes")).on_press(
                        Message::Eva(Event::SelectionApprove(
                            evidence.consent_id.clone(),
                            evidence.context.revision,
                            true,
                        )),
                    ),
                );
            }
        }
        if let Some(source) = eva.selection_approved.as_ref().filter(|_| !reuse_selection) {
            let label = if is_failed_output(&source.source_event_id) {
                "Failed command excerpt will be shared with the next message."
            } else {
                "Selected text will be shared with the next message."
            };
            section = section.push(text(label).size(11));
        }
        if let Some(source) = eva
            .selection_approved
            .as_ref()
            .or(eva.conversation_source.as_ref().filter(|_| reuse_selection))
        {
            let label = if is_failed_output(&source.source_event_id) {
                "Failed command excerpt"
            } else {
                "Selected text"
            };
            section = section
                .push(text(format!("{label} · {} bytes", source.text.len())).size(11))
                .push(scrollable(text(source.text.as_str()).size(12)).height(64));
        }
        if eva.selection_preview.is_some()
            || eva.selection_review.is_some()
            || eva.selection_approved.is_some()
        {
            section = section.push(
                companion_button(text("Discard selected context"))
                    .on_press(Message::Eva(Event::SelectionCancel)),
            );
        }
        Some(section.into())
    }

    fn eva_attention_section(&self, eva: &Eva, context_revision: u64) -> Element<'_, Message> {
        let mut section = column![].spacing(6);
        let (attention, preview) = self.eva_task_attention(eva);
        section = section.push(
            self.eva_trace_widget(
                companion_button(text(format!("Needs you · {}", attention.len())))
                    .on_press(Message::Eva(Event::AttentionToggle)),
                Metric::LocalFact,
                attention.len() as u64,
            ),
        );
        if eva.attention_open {
            for item in attention {
                let selected = eva
                    .attention_review
                    .as_ref()
                    .is_some_and(|selected| item.same_destination(selected));
                section = section.push(
                    companion_button(text(format!("{} · {}", item.title, item.reason.label())))
                        .on_press(Message::Eva(Event::AttentionReview(
                            item.clone(),
                            context_revision,
                        ))),
                );
                if selected {
                    if let Some(preview) = &preview {
                        for label in [preview.task_label, preview.validation_label]
                            .into_iter()
                            .flatten()
                        {
                            section = section.push(text(label).size(11));
                        }
                    }
                    section = section.push(companion_button(text("Open original task")).on_press(
                        Message::Eva(Event::AttentionOpenTask(item, context_revision)),
                    ));
                }
            }
        }
        section.into()
    }

    fn eva_controls(&self) -> Element<'_, Message> {
        let mut controls = row![
            companion_button(text("Follow")).on_press(Message::Eva(Event::Intent(Intent::Follow))),
            companion_button(text("Stay")).on_press(Message::Eva(Event::Intent(Intent::Stay))),
            companion_button(text("Hide")).on_press(Message::Eva(Event::Intent(Intent::Hide))),
            companion_button(text("Recall")).on_press(Message::Eva(Event::Intent(Intent::Recall))),
            checkbox(
                self.eva
                    .as_ref()
                    .is_some_and(|eva| eva.mouse_follow.enabled())
            )
            .label("Follow mouse")
            .on_toggle(|enabled| Message::Eva(Event::FollowMouse(enabled)))
        ];
        if let Some(eva) = self
            .eva
            .as_ref()
            .filter(|eva| eva.closing && eva.close_guarded)
        {
            controls = controls.push(crate::widget_identity_scope::scope_key(
                eva.close_ui_revision,
                companion_button(text(if eva.close_paused_for_work {
                    "Keep window open"
                } else {
                    "Keep window open · Esc"
                }))
                .on_press(Message::Eva(Event::KeepOpen(eva.close_ui_revision))),
            ));
        }
        controls.spacing(4).wrap().into()
    }
    pub(crate) fn eva_settings(&self) -> Element<'_, Message> {
        let skin =
            atlas::Skin::from_key(&self.config.eva_companion_skin).unwrap_or(atlas::Skin::Cat);
        let mut preview = atlas::Request::new(skin, self.eva_preview_pose);
        preview.motion = atlas::Motion::Static;
        preview.mood = self.eva_preview_mood;
        let preview = atlas::sample(preview).expect("static visible preview");
        let mut controls=column![
            text("Eva · one identity across terminals"),
            checkbox(self.config.eva_companion_enabled).label("Shared Eva (next window launch)").on_toggle(|v|Message::Eva(Event::Enabled(v))),
            text("Opt-in; restart this window after saving. Shared mode never falls back to a local pet on disconnect. Disable older terminal pets before using shared mode.").size(12),
            text("Skin — static source sketch preview"),
            pick_list(atlas::Skin::ALL.map(|s|s.key().to_string()).to_vec(),Some(skin.key().to_string()),|s|Message::Eva(Event::Skin(s))),
            text(skin.name()),text(skin.original_sketch()).font(self.mono).size(13),
            text("Implementation-derived static pose / artistic mood preview (not task facts)").size(12),
            pick_list(atlas::Pose::ALL.map(|p|p.key().to_string()).to_vec(),Some(self.eva_preview_pose.key().to_string()),|p|Message::Eva(Event::PreviewPose(p))),
            pick_list(atlas::Mood::ALL.map(|m|m.key().to_string()).to_vec(),Some(self.eva_preview_mood.key().to_string()),|m|Message::Eva(Event::PreviewMood(m))),
            text(preview.lines().join("\n")).font(self.mono).size(8),
            text(preview.accessible_label).size(12),
            checkbox(self.config.eva_companion_high_contrast).label("High contrast Eva").on_toggle(|v|Message::Eva(Event::Contrast(v))),
            text("Motion uses Full / Calm / Static below; reduced motion also stops Eva frame timers. Skin previews are static, never a second live body.").size(12),
            text("Native presentation submission is supported; GPU completion, scanout and compositor destruction proof are not. Strict physical mode requires JWM/compositor proof.").size(12),
        ].spacing(8);
        if let Some(eva) = self.eva.as_ref() {
            controls = controls
                .push(text(eva.host.gate.status()))
                .push(self.eva_controls())
                .push(
                    text(format!(
                        "Task: metadata only · Memory: {} · Audio: owned by Eva",
                        eva.memory_status
                    ))
                    .size(12),
                );
        }
        if let Some(eva) = self.eva.as_ref() {
            controls = controls
                .push(
                    checkbox(eva.host.gate.quiet())
                        .label("Quiet mode — less motion / lower brightness")
                        .on_toggle(|v| Message::Eva(Event::Quiet(v))),
                )
                .push(
                    checkbox(eva.host.gate.night())
                        .label("Night mode — shared night-cat skin / softer motion")
                        .on_toggle(|v| Message::Eva(Event::Night(v))),
                );
            if let Some(error) = eva.host.gate.operation_error() {
                controls = controls.push(text(error.to_string()).size(12));
            }
            let context_revision = eva.context.as_ref().map_or(0, |c| c.revision);
            controls = controls
                .push(text(
                    "Project scope — explicit named assignment; no automatic directory/file access",
                ))
                .push(
                    text(format!(
                        "Current pane project: {}",
                        eva.context
                            .as_ref()
                            .and_then(|c| c.project_id.as_deref())
                            .unwrap_or("none")
                    ))
                    .size(12),
                )
                .push(
                    text_input(
                        "Project ID: letters, digits, _-.: (empty clears)",
                        &eva.project_draft,
                    )
                    .on_input(|v| Message::Eva(Event::ProjectDraft(v))),
                )
                .push(
                    companion_button(text("Assign project / new task scope / clear approvals"))
                        .on_press(Message::Eva(Event::ProjectAssign(context_revision))),
                )
                .push(
                    checkbox(eva.memory_project)
                        .label("Manage current PROJECT scope (not model-memory consent)")
                        .on_toggle(|v| Message::Eva(Event::MemoryProject(v))),
                )
                .push(text(
                    "Archived memory management — never adopts tasks or enables model retrieval",
                ))
                .push(row![
                    companion_button(text("Discover archived scopes"))
                        .on_press(Message::Eva(Event::ScopeDiscover(None))),
                    companion_button(text("More scopes")).on_press_maybe(
                        eva.scope_next
                            .clone()
                            .map(|n| Message::Eva(Event::ScopeDiscover(Some(n))))
                    )
                ]);
            controls = controls.push(row![
                companion_button(text("Discover stored memory scopes"))
                    .on_press(Message::Eva(Event::StoredScopeDiscover(None))),
                companion_button(text("More stored scopes")).on_press_maybe(
                    eva.stored_scope_next
                        .clone()
                        .map(|after| Message::Eva(Event::StoredScopeDiscover(Some(after))))
                )
            ]);
            for scope in &eva.stored_scopes {
                controls = controls.push(
                    companion_button(text(format!("Review stored scope {scope:?}"))).on_press(
                        Message::Eva(Event::ScopeReview(scope.clone(), context_revision)),
                    ),
                );
            }
            for item in &eva.task_scopes {
                controls = controls
                    .push(
                        text(format!(
                            "Task {} · owner {}",
                            item.task_id, item.owner_host_id
                        ))
                        .size(11),
                    )
                    .push(
                        companion_button(text("Review task management access")).on_press(
                            Message::Eva(Event::ScopeReview(
                                shared::MemoryScope::Task(item.task_id.clone()),
                                context_revision,
                            )),
                        ),
                    );
                if let Some(project) = &item.project_id {
                    controls = controls.push(
                        companion_button(text(format!("Review project: {project}"))).on_press(
                            Message::Eva(Event::ScopeReview(
                                shared::MemoryScope::Project(project.clone()),
                                context_revision,
                            )),
                        ),
                    );
                }
            }
            controls = controls
                .push(
                    text_input("Exact archived task/project ID", &eva.archive_draft)
                        .on_input(|v| Message::Eva(Event::ArchiveDraft(v))),
                )
                .push(
                    checkbox(eva.archive_project)
                        .label("Archived ID is a project (otherwise task)")
                        .on_toggle(|v| Message::Eva(Event::ArchiveProject(v))),
                )
                .push(
                    companion_button(text("Review exact archived scope")).on_press(Message::Eva(
                        Event::ScopeReview(
                            if eva.archive_project {
                                shared::MemoryScope::Project(eva.archive_draft.trim().into())
                            } else {
                                shared::MemoryScope::Task(eva.archive_draft.trim().into())
                            },
                            context_revision,
                        ),
                    )),
                );
            if let Some((context, scope, id, digest)) = &eva.scope_review {
                controls = controls
                    .push(
                        text(format!(
                            "Management-only scope {scope:?} · source {} · digest {digest}",
                            context.pane_id
                        ))
                        .size(12),
                    )
                    .push(
                        companion_button(text("Approve exact management scope")).on_press(
                            Message::Eva(Event::ScopeApprove(
                                id.clone(),
                                digest.clone(),
                                context.revision,
                            )),
                        ),
                    );
            }
            if eva.managed_scope.is_some() || eva.scope_review.is_some() {
                controls = controls
                    .push(
                        text(format!("Selected archived scope: {:?}", eva.managed_scope)).size(12),
                    )
                    .push(
                        companion_button(text("Dismiss / return to current scope"))
                            .on_press(Message::Eva(Event::ScopeCurrent)),
                    );
            }
            let history = &eva.host.history;
            let status = match eva
                .history_error
                .as_ref()
                .filter(|(_, at)| *at == history.revision())
            {
                Some((message, _)) => message.as_str(),
                None if history.status().is_empty() => {
                    "Nothing is loaded until you choose Load history."
                }
                None => history.status(),
            };
            controls = controls
                .push(text("Conversation history — read-only, loaded only on request"))
                .push(
                    text("Eva dialogue only. Terminal output and voice transcripts are never included.")
                        .size(12),
                )
                .push(pick_list(
                    shared::history::SCOPES
                        .map(|s| shared::history::scope_label(s).to_string())
                        .to_vec(),
                    Some(shared::history::scope_label(history.scope()).to_string()),
                    |label| Message::Eva(Event::HistoryScope(label)),
                ))
                .push(
                    row![
                        companion_button(text("Load history")).on_press_maybe(
                            (!history.pending())
                                .then_some(Message::Eva(Event::HistoryLoad(false, context_revision)))
                        ),
                        companion_button(text("Older")).on_press_maybe(
                            history
                                .can_load_older()
                                .then_some(Message::Eva(Event::HistoryLoad(true, context_revision)))
                        ),
                    ]
                    .spacing(4),
                )
                .push(text(status).size(12));
            if !eva.history_text.1.is_empty() {
                controls = controls
                    .push(scrollable(text(eva.history_text.1.as_str()).size(12)).height(240));
            }
            controls = controls
                .push(text("Scoped memory — explicit review before every change"))
                .push(companion_button(text("Review saving this exchange")).on_press_maybe(
                    eva.dialogue_save.turn_id().map(|id| Message::Eva(Event::DialogueSave(id.into(), context_revision)))
                ))
                .push(
                    row![
                        companion_button(text("Review saving Eva's last spoken reply")).on_press_maybe(
                            (!eva.host.voice_text.pending())
                                .then_some(Message::Eva(Event::VoiceTextReview(context_revision)))
                        ),
                        companion_button(text("Forget Eva's retained spoken text")).on_press_maybe(
                            (!eva.host.voice_text.pending())
                                .then_some(Message::Eva(Event::VoiceTextForget(context_revision)))
                        ),
                    ]
                    .spacing(4)
                    .wrap(),
                )
                .push(
                    text(
                        match eva
                            .voice_text_error
                            .as_ref()
                            .filter(|(_, at)| *at == eva.host.voice_text.revision())
                        {
                            Some((message, _)) => message.as_str(),
                            None if eva.host.voice_text.status().is_empty() => {
                                "Eva keeps recent spoken replies only briefly in memory. Nothing is saved unless you review it here."
                            }
                            None => eva.host.voice_text.status(),
                        },
                    )
                    .size(12),
                )
                .push(
                    checkbox(eva.memory_global)
                        .label("Manage GLOBAL scope explicitly (otherwise task; not model-memory consent)")
                        .on_toggle(|v| Message::Eva(Event::MemoryGlobal(v))),
                )
                .push(
                    text(if eva.memory_scope().is_some() {
                        "Selected scope is available"
                    } else {
                        "No active task scope; choose global explicitly or start a task"
                    })
                    .size(12),
                )
                .push(
                    row![
                        companion_button(text("View / refresh")).on_press(Message::Eva(Event::MemoryList)),
                        companion_button(text("Clear scope…"))
                            .on_press(Message::Eva(Event::MemoryClear(context_revision)))
                    ]
                    .spacing(4),
                )
                .push(
                    checkbox(eva.memory_paused)
                        .label("Pause memory")
                        .on_toggle(|v| Message::Eva(Event::MemoryPause(v))),
                )
                .push(
                    text_input("Memory key (same key edits after refresh)", &eva.memory_key)
                        .on_input(|v| Message::Eva(Event::MemoryKey(v))),
                )
                .push(
                    text_input("Explicit preference / fact", &eva.memory_value)
                        .on_input(|v| Message::Eva(Event::MemoryValue(v))),
                )
                .push(text("Memory kind for new entries; edits retain their saved kind").size(12))
                .push(pick_list(
                    if eva.host.gate.memory_typed_supported() {
                        [shared::MemoryManagementKind::Note, shared::MemoryManagementKind::Preference,
                            shared::MemoryManagementKind::ProjectKnowledge, shared::MemoryManagementKind::Experience,
                            shared::MemoryManagementKind::Procedure].map(|kind| work_card::memory_kind_label(kind).to_string()).to_vec()
                    } else {
                        vec![work_card::memory_kind_label(shared::MemoryManagementKind::Note).to_string()]
                    },
                    Some(work_card::memory_kind_label(eva.memory_kind).to_string()),
                    |kind| Message::Eva(Event::MemoryKind(kind)),
                ))
                .push(
                    companion_button(text("Propose save / edit…"))
                        .on_press(Message::Eva(Event::MemorySave(context_revision))),
                )
                .push(text(eva.memory_status.clone()).size(12));
            controls = controls
                .push(
                    text_input("Confidence 0–1000 (empty clears)", &eva.memory_confidence)
                        .on_input(|value| Message::Eva(Event::MemoryConfidence(value))),
                )
                .push(
                    text_input(
                        "Confidence half-life in days (optional)",
                        &eva.memory_half_life_days,
                    )
                    .on_input(|value| Message::Eva(Event::MemoryHalfLife(value))),
                );
            for memory in eva.memory_entries.iter().take(64) {
                let entry = &memory.entry;
                controls = controls.push(
                    row![
                        text(format!(
                            "{}: {} · revision {}",
                            entry.key, entry.value, entry.revision
                        ))
                        .size(12)
                        .width(Length::Fill),
                        companion_button(text("Confidence…")).on_press_maybe(
                            eva.host
                                .gate
                                .memory_confidence_supported()
                                .then_some(Message::Eva(Event::MemoryAssess(
                                    entry.id,
                                    entry.revision,
                                    context_revision
                                )))
                        ),
                        companion_button(text("Delete…")).on_press(Message::Eva(
                            Event::MemoryDelete(entry.id, entry.revision, context_revision)
                        ))
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                );
                for line in work_card::memory_detail_lines(memory) {
                    controls = controls.push(text(line).size(11).width(Length::Fill));
                }
                if let Some(context) = eva.context.as_ref() {
                    if eva
                        .plans
                        .model
                        .can_open_memory_report_source(&eva.host, context, memory)
                    {
                        controls =
                            controls.push(companion_button(text("Open report source")).on_press(
                                Message::Eva(Event::MemoryReportSource(
                                    entry.id,
                                    entry.revision,
                                    context_revision,
                                )),
                            ));
                    }
                    if let Some(source) = eva
                        .plans
                        .model
                        .memory_report_source_view(&eva.host, context, memory)
                    {
                        if !source.status.is_empty() {
                            controls = controls.push(text(&source.status).size(11));
                        }
                        if let Some(report) = source.text.as_deref() {
                            controls = controls.push(
                                scrollable(
                                    text(report).font(self.mono).size(11).width(Length::Fill),
                                )
                                .height(Length::Fixed(220.0)),
                            );
                        }
                    }
                }
            }
            if eva.memory_next.is_some() {
                controls = controls.push(
                    companion_button(text("Next memory page"))
                        .on_press(Message::Eva(Event::MemoryMore)),
                );
            }
            if let Some((context, review)) = &eva.memory_review {
                controls = controls
                    .push(
                        text(format!(
                            "Review source {} · {} · digest {}",
                            context.pane_id,
                            match eva.memory_review_kind {
                                Some(kind) => work_card::typed_memory_review_text(kind, review),
                                None => work_card::memory_review_text(review),
                            },
                            review.digest
                        ))
                        .size(12)
                        .width(Length::Fill),
                    )
                    .push(
                        row![
                            companion_button(text("Approve exact change")).on_press(Message::Eva(
                                Event::MemoryApprove(
                                    review.id,
                                    review.digest.clone(),
                                    context.revision
                                )
                            )),
                            companion_button(text("Cancel review"))
                                .on_press(Message::Eva(Event::MemoryCancel))
                        ]
                        .spacing(4),
                    );
            }
        }
        controls.into()
    }
    pub(crate) fn eva_witness<'a>(&'a self, root: Element<'a, Message>) -> Element<'a, Message> {
        if let Some(eva) = self.eva.as_ref() {
            let overlay: Option<Element<'a, Message>> = if eva.closing && !eva.close_paused_for_work
            {
                let mut content=column![text("Closing Frost"),text(eva.host.gate.status().to_string()),text("Eva is leaving this window. Closing before it finishes may keep it from appearing in another window.").size(13)];
                if eva.close_guarded {
                    content = content.push(
                        companion_button(text(if eva.close_paused_for_work {
                            "Keep window open"
                        } else {
                            "Keep window open · Esc"
                        }))
                        .on_press(Message::Eva(Event::KeepOpen(eva.close_ui_revision))),
                    );
                }
                let panel = container(
                    content
                        .push(crate::widget_identity_scope::close_button(
                            eva.close_ui_revision,
                            companion_button(text("Close anyway"))
                                .on_press(Message::Eva(Event::ForceClose(eva.close_ui_revision))),
                        ))
                        .spacing(12),
                )
                .padding(24)
                .style(container::rounded_box);
                let panel = crate::widget_identity_scope::scope_key(eva.close_ui_revision, panel);
                Some(iced::widget::opaque(container(panel).center(Length::Fill)))
            } else if eva.closing && eva.close_guarded && eva.close_paused_for_work {
                let panel = container(
                    row![
                        text("Work is still running. Finish it, or keep this window open."),
                        companion_button(text("Keep window open"))
                            .on_press(Message::Eva(Event::KeepOpen(eva.close_ui_revision))),
                    ]
                    .spacing(12)
                    .align_y(iced::Alignment::Center),
                )
                .padding(12)
                .style(container::rounded_box);
                let panel = crate::widget_identity_scope::scope_key(eva.close_ui_revision, panel);
                Some(container(panel).center_x(Length::Fill).padding(48).into())
            } else {
                self.eva_expression_stage().or_else(|| {
                    let r = eva.walking?;
                    let body = self.eva_glyphs(eva, r.width as f32, r.height as f32, true);
                    Some(iced::widget::pin(body).x(r.x as f32).y(r.y as f32).into())
                })
            };
            let root = crate::widget_identity_scope::transient_overlay(root, overlay);
            let witness = Witness {
                observe_pointer: self.focused
                    && eva.mouse_follow.enabled()
                    && !eva.closing
                    && eva.expression.is_none(),
                serial: eva.generation,
                clear: eva.host.gate.token().is_none(),
                submission: eva.submission.clone(),
            };
            iced::widget::stack![
                root,
                canvas::Canvas::new(witness)
                    .width(Length::Fill)
                    .height(Length::Fill)
            ]
            .into()
        } else {
            root
        }
    }
}
struct ExpressionInput;
impl canvas::Program<Message> for ExpressionInput {
    type State = ();
    fn update(
        &self,
        _: &mut (),
        event: &canvas::Event,
        _: Rectangle,
        _: iced::mouse::Cursor,
    ) -> Option<iced::widget::Action<Message>> {
        match event {
            canvas::Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            }) => Some(
                iced::widget::Action::publish(Message::Eva(Event::ExpressionEscape)).and_capture(),
            ),
            canvas::Event::Keyboard(_)
            | canvas::Event::InputMethod(_)
            | canvas::Event::Mouse(iced::mouse::Event::WheelScrolled { .. }) => {
                Some(iced::widget::Action::capture())
            }
            _ => None,
        }
    }
    fn draw(
        &self,
        _: &(),
        _: &iced::Renderer,
        _: &iced::Theme,
        _: Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        vec![]
    }
}

struct Witness {
    observe_pointer: bool,
    serial: u64,
    clear: bool,
    submission: Arc<Submission>,
}
fn agent_state(status: jterm_core::agent_task::TaskStatus) -> shared::AgentTaskState {
    use jterm_core::agent_task::TaskStatus as T;
    match status {
        T::Created => shared::AgentTaskState::Created,
        T::Starting => shared::AgentTaskState::Starting,
        T::Working => shared::AgentTaskState::Working,
        T::WaitingForApproval => shared::AgentTaskState::WaitingForApproval,
        T::WaitingForHuman => shared::AgentTaskState::WaitingForHuman,
        T::ReadyForReview => shared::AgentTaskState::ReadyForReview,
        T::Completed => shared::AgentTaskState::Completed,
        T::Failed => shared::AgentTaskState::Failed,
        T::Cancelled => shared::AgentTaskState::Cancelled,
        T::Archived => shared::AgentTaskState::Archived,
    }
}

fn agent_validation(
    status: jterm_core::agent_task::TaskValidationStatus,
) -> shared::AgentValidation {
    use jterm_core::agent_task::TaskValidationStatus as V;
    match status {
        V::NotRun => shared::AgentValidation::NotRun,
        V::Running => shared::AgentValidation::Running,
        V::Passed => shared::AgentValidation::Passed,
        V::Failed => shared::AgentValidation::Failed,
        V::Inconclusive => shared::AgentValidation::Inconclusive,
        V::Cancelled => shared::AgentValidation::Cancelled,
    }
}

impl canvas::Program<Message> for Witness {
    type State = ();
    fn update(
        &self,
        _: &mut (),
        event: &canvas::Event,
        _: Rectangle,
        _: iced::mouse::Cursor,
    ) -> Option<iced::widget::Action<Message>> {
        if !self.observe_pointer {
            return None;
        }
        let position = match event {
            canvas::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => Some(*position),
            canvas::Event::Mouse(iced::mouse::Event::CursorLeft) => None,
            _ => return None,
        };
        // Publish without capture so selection, scrolling and links stay live.
        Some(iced::widget::Action::publish(Message::Eva(Event::Pointer(
            position,
        ))))
    }

    fn draw(
        &self,
        _: &(),
        _: &iced::Renderer,
        _: &iced::Theme,
        _: Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        if self.clear {
            self.submission
                .cleared_tree
                .store(self.serial, Ordering::Release);
        }
        vec![]
    }
}
struct Glyphs<'a> {
    walking: bool,
    frame: Option<&'a atlas::Frame>,
    submission: Option<&'a Submission>,
    serial: u64,
    cache: &'a canvas::Cache,
    skin: atlas::Skin,
    contrast: bool,
    dim: bool,
    trace_body: Option<(Motion, &'static str)>,
}
impl canvas::Program<Message> for Glyphs<'_> {
    type State = Option<Rectangle>;
    fn update(
        &self,
        state: &mut Self::State,
        _: &canvas::Event,
        bounds: Rectangle,
        _: iced::mouse::Cursor,
    ) -> Option<iced::widget::Action<Message>> {
        // Moving the overlay must never overwrite the measured home slot.
        if !self.walking && *state != Some(bounds) {
            *state = Some(bounds);
            Some(iced::widget::Action::publish(Message::Eva(
                Event::Geometry(bounds),
            )))
        } else {
            None
        }
    }
    fn draw(
        &self,
        _: &Self::State,
        renderer: &iced::Renderer,
        _: &iced::Theme,
        bounds: Rectangle,
        _: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let Some(atlas_frame) = self.frame else {
            return vec![];
        };
        if let Some(submission) = self.submission {
            submission.body_tree.store(self.serial, Ordering::Release);
            if let Some((motion, pose)) = self.trace_body {
                submission
                    .trace
                    .body_drawn(motion, pose, atlas_frame.frame_index);
            }
        }
        vec![self.cache.draw(renderer, bounds.size(), |frame| {
            let ch = (bounds.height / atlas_frame.height as f32)
                .min(bounds.width / (atlas_frame.width as f32 * 0.6))
                .min(11.0);
            let cw = ch * 0.6;
            let left = (bounds.width - atlas_frame.width as f32 * cw) / 2.0;
            let top = (bounds.height - atlas_frame.height as f32 * ch) / 2.0;
            let palette = self.skin.palette(self.contrast);
            for (index, cell) in atlas_frame.cells.iter().enumerate() {
                if cell.glyph == ' ' {
                    continue;
                }
                let [r, g, b] = palette.color(cell.ink);
                let color = Color::from_rgb8(r, g, b);
                let color = if self.dim && !self.contrast {
                    Color::from_rgb(color.r * 0.78, color.g * 0.78, color.b * 0.78)
                } else {
                    color
                };
                frame.fill_text(canvas::Text {
                    content: cell.glyph.to_string(),
                    position: Point::new(
                        left + (index % atlas_frame.width) as f32 * cw,
                        top + (index / atlas_frame.width) as f32 * ch,
                    ),
                    color,
                    size: (ch * 0.9).into(),
                    font: iced::Font::MONOSPACE,
                    ..Default::default()
                });
            }
        })]
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn label_only_body_updates_preserve_glyph_revision_and_native_publication_guard() {
        let mut body = shared::expressions::LiveBody::default();
        let mut request = atlas::Request::new(atlas::Skin::Cat, atlas::Pose::CurlUp);
        request.motion = atlas::Motion::Static;
        request.mood = atlas::Mood::Tense;
        assert!(body.update_resident(request, None));
        let first = body.frame().unwrap().clone();
        let revision = body.glyph_revision();
        request.mood = atlas::Mood::Angry;
        assert!(body.update_resident(request, None));
        assert_eq!(body.glyph_revision(), revision);
        assert_eq!(body.frame().unwrap().cells, first.cells);
        assert_ne!(
            body.frame().unwrap().accessible_label,
            first.accessible_label
        );
        request.skin = atlas::Skin::Fox;
        assert!(body.update_resident(request, None));
        assert_ne!(body.glyph_revision(), revision);
        let revision = body.glyph_revision();
        assert!(body.update_compact(request, None));
        assert_ne!(body.glyph_revision(), revision);
        request.visible = false;
        body.update_compact(request, None);
        assert!(body.frame().is_none());

        let submission = Submission::default();
        submission.body_after.store(3, Ordering::Release);
        submission.body_pending.store(true, Ordering::Release);
        assert!(!submission.presented());
        submission.body_tree.store(4, Ordering::Release);
        assert!(submission.needs_feedback());
        assert!(submission.presented());
        assert_eq!(submission.body_submitted.load(Ordering::Acquire), 4);
    }

    #[test]
    fn resident_size_transitions_keep_elapsed_sample_and_clear_hidden_frame() {
        let mut body = shared::expressions::LiveBody::default();
        let mut request = atlas::Request::new(atlas::Skin::Fox, atlas::Pose::LookAt);
        request.motion = atlas::Motion::Full;
        request.elapsed_ms = 1_700;
        let status = shared::TaskStatus::NeedsReview;
        assert!(body.update_resident(request, Some(status)));
        let full = body.frame().unwrap().clone();
        assert!(body.update_compact(request, Some(status)));
        let compact = body.frame().unwrap();
        assert_eq!((compact.width, compact.height), (16, 6));
        assert!(compact
            .accessible_label
            .contains(shared::expressions::work_label(status)));
        assert!(body.update_resident(request, Some(status)));
        assert_eq!(body.frame().unwrap(), &full);
        request.visible = false;
        assert!(body.update_compact(request, Some(status)));
        assert!(body.frame().is_none());
    }

    #[test]
    fn workspace_controls_bind_the_exact_packet_and_retire_on_scope_change() {
        let context = shared::ContextRef {
            host_id: "host".into(),
            pane_id: "pane-1".into(),
            task_id: None,
            project_id: Some("mission:test".into()),
            revision: 4,
        };
        let packet = shared::WorkspaceContextPacket {
            schema_version: 1,
            project_id: "mission:test".into(),
            conversation: "jterm:task:v1:[\"host\",\"frost\",\"task\"]".into(),
            revision: 1,
            goal: "Exact source".into(),
            completed: String::new(),
            remaining: String::new(),
            constraints: String::new(),
            materials: Vec::new(),
        };
        let (review, _) =
            shared::workspace_review::Review::begin(packet, context.clone(), Instant::now())
                .unwrap();
        let packet_id = review.packet_id().to_owned();
        let mut eva = Eva::new();
        eva.context = Some(context);
        eva.workspace_review = Some(review);
        eva.interaction(Event::WorkspaceQuestion(
            "older-packet".into(),
            "Wrong question".into(),
        ));
        assert!(eva.workspace_question.is_empty());
        eva.interaction(Event::WorkspaceQuestion(
            packet_id.clone(),
            "Review this source".into(),
        ));
        assert_eq!(eva.workspace_question, "Review this source");
        eva.interaction(Event::WorkspaceCancel("older-packet".into()));
        assert!(eva.workspace_review.is_some());
        eva.clear_consents();
        assert!(eva.workspace_review.is_none());
        assert!(eva.workspace_question.is_empty());
    }

    #[test]
    fn plan_draft_waits_for_pending_and_active_conversation_selection_grants() {
        let context = shared::ContextRef {
            host_id: "host".into(),
            pane_id: "pane-1".into(),
            task_id: None,
            project_id: Some("project".into()),
            revision: 4,
        };
        let mut eva = Eva::new();
        let now = Instant::now();
        let blocked = "Stop sharing selected text before drafting a plan.";
        eva.conversation_selection_pending = true;
        eva.conversation_selection_turn = Some("current-send".into());
        eva.observe_conversation_selection(Some("older-send"), Some(30_000), now);
        eva.observe_conversation_selection(None, None, now);
        assert_eq!(eva.draft_plan(context.clone()).unwrap_err(), blocked);
        eva.observe_conversation_selection(Some("current-send"), Some(30_000), now);
        assert!(!eva.conversation_selection_pending);
        assert_eq!(eva.draft_plan(context.clone()).unwrap_err(), blocked);
        eva.conversation_control(context.clone(), shared::ConversationAction::RevokeSelection);
        assert_ne!(eva.draft_plan(context).unwrap_err(), blocked);
        assert!(eva.plans.model_draft.is_none());
    }

    #[test]
    fn retry_draft_and_failure_status_retire_with_the_exact_conversation() {
        let context = shared::ContextRef {
            host_id: "host".into(),
            pane_id: "pane-1".into(),
            task_id: None,
            project_id: Some("project".into()),
            revision: 4,
        };
        let mut eva = Eva::new();
        eva.context = Some(context.clone());
        eva.dialogue = Some(("turn".into(), context.clone()));
        eva.conversation_id = Some("conversation".into());
        eva.dialogue_status = DialogueStatus::from_wire("provider_Timeout");
        eva.dialogue_save
            .begin("turn", &context, "Original question");
        eva.dialogue_save
            .confirm_conversation("turn", &context, "conversation");
        eva.dialogue_save
            .observe("turn", &context, "provider_Timeout", None);
        assert_eq!(
            eva.failed_message(),
            Some(("turn", "conversation", "Original question"))
        );
        eva.draft = text_editor::Content::with_text("Independent draft");
        assert!(!eva.can_fill_retry_draft());
        eva.retire_retry_draft();
        assert_eq!(eva.draft.text(), "Independent draft");
        eva.draft = text_editor::Content::with_text("Original question");
        eva.retry_draft = true;
        eva.clear_dialogue_scope();
        assert!(eva.draft.is_empty());
        assert_eq!(eva.dialogue_status, DialogueStatus::READY);
        assert_eq!(eva.failed_message(), None);
    }

    #[test]
    fn follow_motion_is_opt_in_and_never_captures_the_terminal_pointer() {
        use iced::widget::canvas::Program;
        let mut witness = Witness {
            observe_pointer: false,
            serial: 1,
            clear: false,
            submission: Arc::new(Submission::default()),
        };
        let position = Point::new(250., 90.);
        let moved = canvas::Event::Mouse(iced::mouse::Event::CursorMoved { position });
        let dispatch = |w: &Witness, e: &canvas::Event| {
            w.update(
                &mut (),
                e,
                Rectangle::default(),
                iced::mouse::Cursor::Available(position),
            )
        };
        assert!(dispatch(&witness, &moved).is_none());
        witness.observe_pointer = true;
        let (message, _, status) = dispatch(&witness, &moved).unwrap().into_inner();
        assert!(matches!(message, Some(Message::Eva(Event::Pointer(Some(p)))) if p == position));
        assert_eq!(status, iced::event::Status::Ignored);
        let click =
            canvas::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left));
        assert!(dispatch(&witness, &click).is_none());
        let left = canvas::Event::Mouse(iced::mouse::Event::CursorLeft);
        assert!(matches!(
            dispatch(&witness, &left).unwrap().into_inner().0,
            Some(Message::Eva(Event::Pointer(None)))
        ));
    }

    #[test]
    fn default_navigation_hosts_body_without_opening_inspector() {
        assert_eq!(navigation_slot(280., 700.), Some((240., 242.)));
        assert_eq!(navigation_slot(240., 500.), Some((120., 121.)));
        assert_eq!(navigation_slot(280., 300.), None);
        assert_eq!(navigation_slot(112., 322.), Some(MINI_SLOT));
        assert_eq!(navigation_slot(112., 321.), None);
        assert_eq!(navigation_slot(111., 322.), None);
        assert_eq!(navigation_grid(navigation_slot(200., 350.)), BodyGrid::Mini);
        assert_eq!(
            navigation_grid(navigation_slot(200., 420.)),
            BodyGrid::Compact
        );
        assert_eq!(navigation_grid(navigation_slot(280., 700.)), BodyGrid::Full);
        assert_eq!(navigation_slot(f32::NAN, 700.), None);
    }
    #[test]
    fn selection_consent_binds_snapshot_source_and_context() {
        let c = shared::ContextRef {
            host_id: "host-a".into(),
            pane_id: "pane-1".into(),
            task_id: Some("task-a".into()),
            project_id: Some("project-a".into()),
            revision: 7,
        };
        let p: (shared::ContextRef, String, String) = (
            c.clone(),
            "selected only".into(),
            "selection-uuid-1:2-3:4".into(),
        );
        assert!(shared::identifier(&p.2));
        let mut e = shared::SelectionEvidence {
            context: c.clone(),
            text: p.1.clone(),
            consent_id: "consent-1".into(),
            source_event_id: p.2.clone(),
            captured_at_ms: 1,
        };
        assert!(selection_matches(Some(&c), &p, &e));
        e.source_event_id = "replacement".into();
        assert!(!selection_matches(Some(&c), &p, &e));
        e.source_event_id = p.2.clone();
        e.text.push('x');
        assert!(!selection_matches(Some(&c), &p, &e));
        e.text = p.1.clone();
        e.context.project_id = Some("project-b".into());
        assert!(!selection_matches(Some(&c), &p, &e));
    }
    #[test]
    fn archived_management_review_cannot_cross_revision_digest_or_pane() {
        let c = shared::ContextRef {
            host_id: "host-a".into(),
            pane_id: "pane-1".into(),
            task_id: Some("current-task".into()),
            project_id: None,
            revision: 7,
        };
        let pending = (
            c.clone(),
            shared::MemoryScope::Task("old-task".into()),
            "review-1".into(),
            "digest-1".into(),
        );
        assert!(scope_approval_matches(
            Some(&c),
            &pending,
            "review-1",
            "digest-1",
            7
        ));
        assert!(!scope_approval_matches(
            Some(&c),
            &pending,
            "review-1",
            "changed",
            7
        ));
        assert!(!scope_approval_matches(
            Some(&c),
            &pending,
            "review-2",
            "digest-1",
            7
        ));
        assert!(!scope_approval_matches(
            Some(&c),
            &pending,
            "review-1",
            "digest-1",
            8
        ));
        let mut moved = c.clone();
        moved.pane_id = "pane-2".into();
        assert!(!scope_approval_matches(
            Some(&moved),
            &pending,
            "review-1",
            "digest-1",
            7
        ));
        assert_eq!(c.task_id.as_deref(), Some("current-task"));
    }
    #[test]
    fn native_iced_software_raster_all_skins_and_poses() {
        use canvas::Program;
        use iced::advanced::{
            graphics::{geometry::Renderer as _, Viewport},
            Renderer as _,
        };
        let bounds = Rectangle::new(Point::ORIGIN, iced::Size::new(240., 242.));
        let mut renderer = iced::Renderer::Secondary(iced_tiny_skia::Renderer::new(
            iced::Font::MONOSPACE,
            12.into(),
        ));
        let mut sheet = image::RgbaImage::new(8 * 240, 34 * 242);
        for (x, skin) in atlas::Skin::ALL.into_iter().enumerate() {
            let samples = atlas::Pose::ALL
                .into_iter()
                .map(|pose| (pose, None))
                .chain([
                    (atlas::Pose::LookAt, Some(shared::TaskStatus::Running)),
                    (atlas::Pose::LookAt, Some(shared::TaskStatus::NeedsReview)),
                    (
                        atlas::Pose::CelebrateBriefly,
                        Some(shared::TaskStatus::Succeeded),
                    ),
                    (atlas::Pose::GuardFailure, Some(shared::TaskStatus::Failed)),
                ]);
            let samples = samples.collect::<Vec<_>>();
            let samples = samples
                .iter()
                .copied()
                .map(|(pose, status)| (pose, status, false))
                .chain(
                    samples
                        .iter()
                        .copied()
                        .map(|(pose, status)| (pose, status, true)),
                );
            for (y, (pose, work_pose, compact)) in samples.enumerate() {
                let mut request = atlas::Request::new(skin, pose);
                request.motion = atlas::Motion::Static;
                let mut body = shared::expressions::LiveBody::default();
                if compact {
                    body.update_compact(request, work_pose);
                } else {
                    body.update_resident(request, work_pose);
                }
                let frame = body.frame().unwrap();
                if let Some(status) = work_pose {
                    assert!(frame
                        .accessible_label
                        .contains(shared::expressions::work_label(status)));
                }
                let bounds = if compact {
                    Rectangle::new(Point::ORIGIN, iced::Size::new(120., 121.))
                } else {
                    bounds
                };
                let pixel_width = bounds.width as u32;
                let pixel_height = bounds.height as u32;
                let cache = canvas::Cache::new();
                let glyphs = Glyphs {
                    walking: false,
                    frame: Some(frame),
                    submission: None,
                    serial: 0,
                    cache: &cache,
                    skin,
                    contrast: false,
                    dim: false,
                    trace_body: None,
                };
                renderer.reset(bounds);
                for geometry in glyphs.draw(
                    &None,
                    &renderer,
                    &iced::Theme::Dark,
                    bounds,
                    iced::mouse::Cursor::Unavailable,
                ) {
                    renderer.draw_geometry(geometry);
                }
                let iced::Renderer::Secondary(software) = &mut renderer else {
                    unreachable!()
                };
                let mut pixels = tiny_skia::Pixmap::new(pixel_width, pixel_height).unwrap();
                let mut mask = tiny_skia::Mask::new(pixel_width, pixel_height).unwrap();
                software.draw(
                    &mut pixels.as_mut(),
                    &mut mask,
                    &Viewport::with_physical_size(iced::Size::new(pixel_width, pixel_height), 1.),
                    &[bounds],
                    Color::TRANSPARENT,
                );
                assert!(
                    pixels
                        .data()
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|p| p[3] > 0)
                        .count()
                        > 100,
                    "missing native glyph raster: {} {}",
                    skin.key(),
                    pose.key()
                );
                // Iced tiny-skia targets softbuffer's BGRA-premultiplied layout;
                // a PNG is straight RGBA. Preserve the actual native colors.
                let mut rgba = pixels.data().to_vec();
                for pixel in rgba.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                    let alpha = pixel[3] as u32;
                    for c in &mut pixel[..3] {
                        if let Some(value) = (*c as u32 * 255 + alpha / 2).checked_div(alpha) {
                            *c = value.min(255) as u8;
                        }
                    }
                }
                if skin == atlas::Skin::Fox {
                    assert!(
                        rgba.as_chunks::<4>()
                            .0
                            .iter()
                            .any(|p| p[3] > 100 && p[0] as u16 > p[2] as u16 + 20),
                        "Fox native palette must remain orange, not BGR-blue"
                    );
                }
                let tile = image::RgbaImage::from_raw(pixel_width, pixel_height, rgba).unwrap();
                image::imageops::replace(&mut sheet, &tile, (x * 240) as i64, (y * 242) as i64);
            }
        }
        if let Some(dir) = std::env::var_os("EVA_NATIVE_QA_DIR") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).unwrap();
            sheet.save(dir.join("frost-eva-native-atlas.png")).unwrap();
            std::fs::write(dir.join("frost-eva-native-atlas.txt"),"Actual Iced tiny-skia glyph raster, native BGRA-premultiplied converted to straight RGBA for PNG. Columns: cat fox robot ghost cursor beetle night stardust. Rows: idle blink peek sit curl_up stretch retreat walk listen speak guard_failure celebrate_briefly look_at. Static; seed=0; elapsed_ms=0; 240x242 logical px; scale=1. Not WGPU/window/compositor/IME evidence. Atlas is implementation-derived, not source raster extraction.").unwrap();
        }
    }
    // Exact native ordering and registration lifetime are tested by the
    // production-source harness and real X11 matrix, not source-text searches.
    #[test]
    fn shared_eva_defaults_on_and_settings_round_trip() {
        let config = crate::config::Config::default();
        assert!(config.eva_companion_enabled);
        assert!(
            crate::config::Config::from_toml("")
                .unwrap()
                .eva_companion_enabled
        );
        let mut config = config;
        config.eva_companion_enabled = false;
        config.eva_companion_skin = "fox".into();
        config.eva_companion_high_contrast = true;
        let encoded = toml::to_string(&config).unwrap();
        let restored: crate::config::Config = toml::from_str(&encoded).unwrap();
        assert!(!restored.eva_companion_enabled);
        assert_eq!(restored.eva_companion_skin, "fox");
        assert!(restored.eva_companion_high_contrast);
        let example: crate::config::Config =
            toml::from_str(include_str!("../config.toml.example")).unwrap();
        assert!(example.eva_companion_enabled);
        assert_eq!(example.eva_companion_skin, "cat");
    }
    #[test]
    fn memory_approval_binds_exact_review_digest_and_source_context() {
        let context = shared::ContextRef {
            host_id: "h".into(),
            pane_id: "pane-1".into(),
            task_id: Some("task-1".into()),
            project_id: None,
            revision: 4,
        };
        let review = shared::MemoryReview {
            id: 1,
            digest: "exact".into(),
            target: None,
            generation: 1,
            change: shared::MemoryChange::Clear {
                scope: shared::MemoryScope::Task("task-1".into()),
            },
        };
        let pending = (context.clone(), review);
        assert!(review_matches(Some(&context), &pending, 1, "exact", 4));
        assert!(!review_matches(Some(&context), &pending, 2, "exact", 4));
        assert!(!review_matches(Some(&context), &pending, 1, "replaced", 4));
        let mut moved = context.clone();
        moved.pane_id = "pane-2".into();
        assert!(!review_matches(Some(&moved), &pending, 1, "exact", 4));
        moved = context.clone();
        moved.revision = 5;
        assert!(!review_matches(Some(&moved), &pending, 1, "exact", 4));
        assert!(!review_matches(None, &pending, 1, "exact", 4));
    }
    #[test]
    fn body_submission_is_once_per_authorized_draw_not_grant_receipt() {
        let s = Submission::default();
        s.body_after.store(10, Ordering::Release);
        s.body_pending.store(true, Ordering::Release);
        assert!(!s.presented());
        s.body_tree.store(10, Ordering::Release);
        assert!(!s.presented());
        s.body_tree.store(11, Ordering::Release);
        assert!(s.presented());
        assert!(!s.presented());
        assert_eq!(s.body_submitted.load(Ordering::Acquire), 11);
    }
    #[test]
    fn task_memory_scope_is_unique_across_windows_with_identical_local_counters() {
        let a = task_reference("frost-window-a-uuid", 0, 1);
        let b = task_reference("frost-window-b-uuid", 0, 1);
        assert_ne!(a, b);
        assert!(shared::identifier(&a));
        assert!(shared::identifier(&b));
        assert_ne!(shared::MemoryScope::Task(a), shared::MemoryScope::Task(b));
    }
    #[test]
    fn failed_present_then_body_free_draw_cannot_ack_stale_body() {
        let s = Submission::default();
        s.body_after.store(10, Ordering::Release);
        s.body_pending.store(true, Ordering::Release);
        s.begin_draw();
        s.body_tree.store(11, Ordering::Release); // renderer present fails: no presented() callback
        s.begin_draw();
        s.cleared_tree.store(12, Ordering::Release); // next native frame has no body
        assert!(!s.presented());
        assert_eq!(s.body_submitted.load(Ordering::Acquire), 0);
        assert!(s.body_pending.load(Ordering::Acquire));
    }
    #[test]
    fn delayed_snapshot_cannot_be_relabelled_as_a_new_clear_frame() {
        let s = Submission::default();
        s.after.store(7, Ordering::Release);
        s.pending.store(true, Ordering::Release);
        s.cleared_tree.store(8, Ordering::Release);
        let old = s.snapshot();
        s.after.store(9, Ordering::Release);
        s.cleared_tree.store(12, Ordering::Release);
        assert!(!s.presented_snapshot(old));
        assert!(s.pending.load(Ordering::Acquire));
        assert!(s.presented_snapshot(s.snapshot()));
        assert_eq!(s.submitted.load(Ordering::Acquire), 12);
    }
    #[test]
    fn receipt_and_old_frame_are_not_retirement() {
        let s = Submission::default();
        s.after.store(7, Ordering::Release);
        s.pending.store(true, Ordering::Release);
        s.cleared_tree.store(7, Ordering::Release);
        assert!(!s.presented());
        assert!(s.pending.load(Ordering::Acquire));
        s.cleared_tree.store(8, Ordering::Release);
        assert!(s.presented());
        assert!(!s.presented());
        assert_eq!(s.submitted.load(Ordering::Acquire), 8);
    }
    #[test]
    fn atlas_all_skin_pose_modes_native_cache_inputs_are_bounded() {
        for skin in atlas::Skin::ALL {
            for pose in atlas::Pose::ALL {
                for motion in [
                    atlas::Motion::Full,
                    atlas::Motion::Calm,
                    atlas::Motion::Static,
                ] {
                    let mut req = atlas::Request::new(skin, pose);
                    req.motion = motion;
                    let frame = atlas::sample(req).unwrap();
                    assert_eq!(frame.cells.len(), frame.width * frame.height);
                    assert!(frame.cells.iter().all(|c| c.glyph.is_ascii()));
                    if motion == atlas::Motion::Static {
                        assert!(frame.next_frame_in_ms.is_none());
                    }
                    req.visible = false;
                    assert!(atlas::sample(req).is_none());
                }
            }
        }
    }
}
