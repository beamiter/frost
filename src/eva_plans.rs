//! Native Iced controls over the shared, context-bound plan work card.
use super::{companion_button, Event as EvaEvent};
use crate::Message;
use companion_host::{
    plan_draft::{self, PlanDraft},
    plan_work_card::{
        Action, DraftTask, PlanRecoveryCode, PlanWorkCard, Proposal, ReportRecoveryCode,
        ReportReleaseApproval, ReportRetentionView, Review, View,
    },
    ContextRef, SharedHost,
};
use iced::widget::{
    checkbox, column, container, pick_list, row, scrollable, text, text_editor, text_input,
};
use iced::{Element, Length};
use jterm_core::review_input::contains_noncontrol_visual_spoofing;
use std::{sync::Arc, time::Instant};

const ROLES: [&str; 6] = [
    "architect",
    "research",
    "coding",
    "testing",
    "review",
    "optimization",
];

#[derive(Clone, PartialEq)]
pub(crate) enum Event {
    Toggle,
    Catalog,
    ToggleReports,
    ListReports,
    SelectReport(String),
    ReadReport(String),
    ReviewReportProcedure {
        plan_id: String,
        report_digest: String,
    },
    ExportReportRecovery(String),
    CancelReportRecovery(String),
    ReportRecoveryInput(String),
    ClaimReportRecovery(String),
    ReportRecoveryOfferText {
        plan_id: String,
        report_digest: String,
        code: String,
        action: text_editor::Action,
    },
    PreviewReportRelease(String),
    ReportReleaseConsent {
        plan_id: String,
        report_digest: String,
        release_digest: String,
        value: bool,
    },
    ReleaseReport {
        plan_id: String,
        release_digest: String,
    },
    ReportText {
        plan_id: String,
        action: text_editor::Action,
    },
    SelectPlan(String),
    Review(String),
    SelectNode(String),
    SelectProposal(String),
    ProposeRepair {
        plan_id: String,
        node_id: String,
        review: String,
    },
    PrepareNode {
        plan_id: String,
        node_id: String,
    },
    Bind {
        plan_id: String,
        node_id: String,
        proposal_id: String,
        proposal_digest: String,
    },
    Approve(String),
    RetirementConsent {
        plan_id: String,
        digest: String,
        value: bool,
    },
    Retire {
        plan_id: String,
        digest: String,
    },
    SealReport(String),
    PreviewReportRetention(String),
    ReportRetentionConsent {
        plan_id: String,
        report_digest: String,
        retention_digest: String,
        value: bool,
    },
    RetireRetainingReport {
        plan_id: String,
        retention_digest: String,
    },
    ToggleTransfer,
    Destination(String),
    Export {
        plan_id: String,
        receiver_address: String,
    },
    TransferCode(String),
    Claim(String),
    ToggleAuthor,
    ToggleRecovery,
    ExportRecovery(String),
    CancelRecovery(String),
    RecoveryCode(String),
    ClaimRecovery(String),
    RecoveryOfferText {
        plan_id: String,
        code: String,
        action: text_editor::Action,
    },
    DraftGoal(String),
    DraftWithEva,
    LoadDraft,
    TaskId(String),
    Role(String),
    Goal(String),
    Dependencies(String),
    AddTask,
    RemoveTask,
    Save,
}

impl std::fmt::Debug for Event {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Draft text and one-use transfer codes do not enter message diagnostics.
        output.write_str("ProjectPlansEvent(..)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyKind {
    ReceiverAddress,
    Offer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Choice {
    id: String,
    label: String,
}
impl std::fmt::Display for Choice {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        output.write_str(&self.label)
    }
}

pub(super) struct Plans {
    pub(super) model: PlanWorkCard,
    context: Option<ContextRef>,
    view: Option<View>,
    signature: String,
    available: bool,
    open: bool,
    transfer_open: bool,
    author_open: bool,
    reports_open: bool,
    selected_report: Option<String>,
    report_content: text_editor::Content,
    report_snapshot: Option<(String, Arc<str>)>,
    report_recovery_code: String,
    report_recovery_content: text_editor::Content,
    report_recovery_snapshot: Option<(String, String, String)>,
    release_consent: bool,
    release_key: Option<(String, String, String)>,
    selected_plan: Option<String>,
    selected_node: Option<String>,
    selected_proposal: Option<String>,
    retirement_consent: bool,
    retention_consent: bool,
    retention_key: Option<(String, String, String)>,
    destination: String,
    transfer_code: String,
    recovery_open: bool,
    recovery_code: String,
    recovery_offer_content: text_editor::Content,
    recovery_snapshot: Option<(String, String)>,
    draft_goal: String,
    pub(super) model_draft: Option<PlanDraft>,
    draft: Vec<DraftTask>,
    task_id: String,
    role: String,
    goal: String,
    dependencies: String,
    saved_plan: Option<String>,
    status: String,
}
impl Default for Plans {
    fn default() -> Self {
        Self {
            model: PlanWorkCard::default(),
            context: None,
            view: None,
            signature: String::new(),
            available: false,
            open: false,
            transfer_open: false,
            author_open: false,
            reports_open: false,
            selected_report: None,
            report_content: text_editor::Content::new(),
            report_snapshot: None,
            report_recovery_code: String::new(),
            report_recovery_content: text_editor::Content::new(),
            report_recovery_snapshot: None,
            release_consent: false,
            release_key: None,
            selected_plan: None,
            selected_node: None,
            selected_proposal: None,
            retirement_consent: false,
            retention_consent: false,
            retention_key: None,
            destination: String::new(),
            transfer_code: String::new(),
            recovery_open: false,
            recovery_code: String::new(),
            recovery_offer_content: text_editor::Content::new(),
            recovery_snapshot: None,
            draft_goal: String::new(),
            model_draft: None,
            draft: Vec::new(),
            task_id: String::new(),
            role: "coding".into(),
            goal: String::new(),
            dependencies: String::new(),
            saved_plan: None,
            status: String::new(),
        }
    }
}

impl Plans {
    pub(super) fn clear_authority(&mut self) {
        self.model = PlanWorkCard::default();
        self.view = None;
        self.signature.clear();
        self.available = false;
        self.selected_plan = None;
        self.selected_node = None;
        self.selected_proposal = None;
        self.retirement_consent = false;
        self.retention_consent = false;
        self.retention_key = None;
        self.destination.clear();
        self.transfer_code.clear();
        self.transfer_open = false;
        self.saved_plan = None;
        self.status.clear();
        self.model_draft = None;
        self.clear_recovery();
        self.clear_reports();
    }

    fn adopt_scope(&mut self, context: Option<&ContextRef>) {
        if self.context.as_ref() != context {
            let open = self.open;
            let same_author_scope =
                self.context
                    .as_ref()
                    .zip(context)
                    .is_some_and(|(old, next)| {
                        old.host_id == next.host_id
                            && old.pane_id == next.pane_id
                            && old.project_id == next.project_id
                    });
            let author = same_author_scope.then(|| {
                (
                    std::mem::take(&mut self.draft),
                    std::mem::take(&mut self.task_id),
                    std::mem::take(&mut self.role),
                    std::mem::take(&mut self.goal),
                    std::mem::take(&mut self.dependencies),
                    self.author_open,
                )
            });
            *self = Self::default();
            self.open = open;
            self.context = context.cloned();
            if let Some((draft, task_id, role, goal, dependencies, author_open)) = author {
                self.draft = draft;
                self.task_id = task_id;
                self.role = role;
                self.goal = goal;
                self.dependencies = dependencies;
                self.author_open = author_open;
            }
        }
    }

    pub(super) fn sync(
        &mut self,
        host: &mut SharedHost,
        context: Option<&ContextRef>,
        now: Instant,
        card_visible: bool,
    ) -> bool {
        let previous_scope = self.context.clone();
        let previous_source = self.model.memory_report_source_revision();
        self.adopt_scope(context);
        self.model.drain(host, context, now);
        let available = PlanWorkCard::enabled(host)
            && context.is_some_and(|context| context.project_id.is_some());
        let mut changed = previous_scope.as_ref() != context
            || available != self.available
            || previous_source != self.model.memory_report_source_revision();
        self.available = available;
        if !available {
            changed |= self.view.take().is_some();
            changed |= self.model_draft.take().is_some();
            self.signature.clear();
            self.clear_reports();
            self.retention_consent = false;
            self.retention_key = None;
            self.clear_recovery();
            return changed;
        }
        if !self.open || !card_visible {
            return changed;
        }
        let next = context.and_then(|context| self.model.view(host, context));
        let next_report = next
            .as_ref()
            .and_then(|view| view.retained_reports.as_ref())
            .and_then(|reports| reports.report.as_ref());
        let report_changed = self.report_snapshot.as_ref().map(|(id, text)| (id, text))
            != next_report.map(|report| (&report.plan_id, &report.text));
        let signature = serde_json::to_string(&next.as_ref().map(|view| {
            (
                &view.project_id,
                &view.rows,
                view.loaded,
                view.pending,
                &view.status,
                &view.saved_plan,
                &view.review,
                &view.proposals,
                &view.binding,
                view.preparation_supported,
                &view.receiver_address,
                &view.transfer,
                &view.report_retention,
                &view.plan_recovery,
                view.retained_reports.as_ref().map(|reports| {
                    (
                        reports.loaded,
                        &reports.rows,
                        &reports.status,
                        reports.release_supported,
                        &reports.release_approval,
                        reports.recovery_supported,
                        &reports.recovery_offer,
                        reports.report.as_ref().map(|report| &report.plan_id),
                    )
                }),
            )
        }))
        .expect("plan view metadata serialization");
        if signature == self.signature && !report_changed {
            return changed;
        }
        self.signature = signature;
        if next
            .as_ref()
            .is_none_or(|view| view.retained_reports.is_none())
        {
            self.clear_reports();
        } else {
            if let Some(reports) = next
                .as_ref()
                .and_then(|view| view.retained_reports.as_ref())
            {
                if reports.loaded
                    && self
                        .selected_report
                        .as_ref()
                        .is_some_and(|id| !reports.rows.iter().any(|row| &row.plan_id == id))
                {
                    self.selected_report = None;
                }
            }
            if report_changed {
                if let Some(report) = next_report {
                    self.report_content = text_editor::Content::with_text(report.text.as_ref());
                    self.report_snapshot = Some((report.plan_id.clone(), Arc::clone(&report.text)));
                } else {
                    self.report_content = text_editor::Content::new();
                    self.report_snapshot = None;
                }
            }
        }
        let previous_status = self.view.as_ref().map(|view| view.status.clone());
        if let Some(view) = &next {
            if view.saved_plan.is_some() && view.saved_plan != self.saved_plan {
                self.saved_plan = view.saved_plan.clone();
                self.selected_plan = view.saved_plan.clone();
                self.draft.clear();
                self.clear_editor();
            }
            if view.status == "Plan claimed. Review it in this pane."
                && previous_status.as_deref() != Some(view.status.as_str())
            {
                self.transfer_code.clear();
            }
            if view.loaded
                && self
                    .selected_plan
                    .as_ref()
                    .is_some_and(|id| !view.rows.iter().any(|row| &row.plan_id == id))
            {
                self.selected_plan = None;
                self.selected_node = None;
                self.selected_proposal = None;
                self.retirement_consent = false;
            }
        }
        let previous_review = self.view.as_ref().and_then(|view| view.review.as_ref());
        let next_review = next.as_ref().and_then(|view| view.review.as_ref());
        if serde_json::to_string(&previous_review).ok() != serde_json::to_string(&next_review).ok()
        {
            self.retirement_consent = false;
            self.retention_consent = false;
            self.selected_node = None;
            self.selected_proposal = None;
        }
        let retention_key = next
            .as_ref()
            .and_then(|view| {
                view.report_retention.as_ref().filter(|retention| {
                    retention.can_preview
                        && self.selected_plan.as_ref() == Some(&retention.plan_id)
                        && view
                            .review
                            .as_ref()
                            .is_some_and(|review| review.plan_id == retention.plan_id)
                })
            })
            .and_then(|retention| {
                retention.approval.as_ref().map(|approval| {
                    (
                        retention.plan_id.clone(),
                        approval.report_digest.clone(),
                        approval.retention_digest.clone(),
                    )
                })
            });
        if self.retention_key != retention_key {
            self.retention_key = retention_key;
            self.retention_consent = false;
        }
        self.view = next;
        let report_recovery = self
            .view
            .as_ref()
            .and_then(|view| view.retained_reports.as_ref())
            .filter(|reports| reports.recovery_supported);
        if report_recovery.is_none() {
            self.clear_report_recovery();
        } else {
            let offer = report_recovery.and_then(|reports| reports.recovery_offer.as_ref());
            let snapshot = offer.map(|offer| {
                (
                    offer.plan_id.clone(),
                    offer.report_digest.clone(),
                    offer.code.clone(),
                )
            });
            if self.report_recovery_snapshot != snapshot {
                self.report_recovery_content =
                    text_editor::Content::with_text(offer.map_or("", |offer| offer.code.as_str()));
                self.report_recovery_snapshot = snapshot;
            }
        }
        let recovery = self
            .view
            .as_ref()
            .and_then(|view| view.plan_recovery.as_ref());
        if recovery.is_none() {
            self.clear_recovery();
        } else {
            let offer = recovery.and_then(|recovery| recovery.offer.as_ref());
            let snapshot = offer.map(|offer| (offer.plan_id.clone(), offer.code.clone()));
            if self.recovery_snapshot != snapshot {
                self.recovery_offer_content =
                    text_editor::Content::with_text(offer.map_or("", |offer| offer.code.as_str()));
                self.recovery_snapshot = snapshot;
            }
        }
        let release_key = self.release_approval().map(|approval| {
            (
                approval.plan_id.clone(),
                approval.report_digest.clone(),
                approval.release_digest.clone(),
            )
        });
        if self.release_key != release_key {
            self.release_key = release_key;
            self.release_consent = false;
        }
        true
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.model.deadline()
    }

    pub(super) fn manages_proposal(&self, id: &str) -> bool {
        self.model.manages_proposal(id)
    }

    pub(super) fn copy(&self, kind: CopyKind, context: &ContextRef) -> Option<String> {
        if self.context.as_ref() != Some(context) || !self.available || !self.open {
            return None;
        }
        let view = self.view.as_ref()?;
        match kind {
            CopyKind::ReceiverAddress => Some(view.receiver_address.clone()),
            CopyKind::Offer => view
                .transfer
                .as_ref()
                .filter(|offer| {
                    self.review()
                        .is_some_and(|review| review.plan_id == offer.plan_id)
                })
                .map(|offer| offer.code.clone()),
        }
    }

    fn review(&self) -> Option<&Review> {
        self.view
            .as_ref()?
            .review
            .as_ref()
            .filter(|review| Some(&review.plan_id) == self.selected_plan.as_ref())
    }

    fn can_prepare(&self, context: &ContextRef, plan_id: &str, node_id: &str) -> bool {
        self.available
            && self.open
            && self.context.as_ref() == Some(context)
            && self.view.as_ref().is_some_and(|view| {
                view.loaded
                    && !view.pending
                    && view.preparation_supported
                    && view.binding.as_ref().is_none_or(|binding| binding.prepared)
            })
            && self.selected_node.as_deref() == Some(node_id)
            && self.review().is_some_and(|review| {
                review.plan_id == plan_id
                    && review
                        .nodes
                        .iter()
                        .any(|node| node.node_id == node_id && node.state == "ready")
            })
    }

    fn can_repair(&self, context: &ContextRef, plan_id: &str, node_id: &str) -> bool {
        self.available
            && self.open
            && self.context.as_ref() == Some(context)
            && self
                .view
                .as_ref()
                .is_some_and(|view| view.loaded && !view.pending && view.repair_supported)
            && self.review().is_some_and(|review| {
                review.plan_id == plan_id
                    && review
                        .nodes
                        .iter()
                        .any(|node| node.node_id == node_id && review.can_propose_repair(node))
            })
    }

    fn repair_action(
        &self,
        context: &ContextRef,
        plan_id: &str,
        node_id: &str,
        reviewed: &str,
    ) -> Option<Action> {
        let review = self.review()?;
        (self.can_repair(context, plan_id, node_id)
            && serde_json::to_string(review).ok()? == reviewed)
            .then(|| Action::ProposeRepair {
                plan_id: plan_id.into(),
                node_id: node_id.into(),
            })
    }

    fn proposal(&self) -> Option<&Proposal> {
        self.view
            .as_ref()?
            .proposals
            .iter()
            .find(|proposal| Some(&proposal.proposal_id) == self.selected_proposal.as_ref())
    }

    fn report_retention(&self) -> Option<&ReportRetentionView> {
        let review = self.review()?;
        self.view
            .as_ref()?
            .report_retention
            .as_ref()
            .filter(|retention| retention.plan_id == review.plan_id)
    }

    fn clear_editor(&mut self) {
        self.task_id.clear();
        self.goal.clear();
        self.dependencies.clear();
    }

    fn clear_recovery(&mut self) {
        self.recovery_open = false;
        self.recovery_code.clear();
        self.recovery_offer_content = text_editor::Content::new();
        self.recovery_snapshot = None;
    }

    fn recovery_offer(&self) -> Option<&PlanRecoveryCode> {
        let review = self.review()?;
        self.view
            .as_ref()?
            .plan_recovery
            .as_ref()?
            .offer
            .as_ref()
            .filter(|offer| offer.plan_id == review.plan_id)
    }

    fn clear_reports(&mut self) {
        self.clear_report_recovery();
        self.reports_open = false;
        self.selected_report = None;
        self.report_content = text_editor::Content::new();
        self.report_snapshot = None;
        self.release_key = None;
        self.release_consent = false;
    }

    fn clear_report_recovery(&mut self) {
        self.report_recovery_code.clear();
        self.report_recovery_content = text_editor::Content::new();
        self.report_recovery_snapshot = None;
    }

    fn report_recovery_supported(&self) -> bool {
        self.view
            .as_ref()
            .and_then(|view| view.retained_reports.as_ref())
            .is_some_and(|reports| reports.recovery_supported)
    }

    fn report_recovery_candidate(&self, plan_id: &str) -> bool {
        self.view
            .as_ref()
            .and_then(|view| view.retained_reports.as_ref())
            .is_some_and(|reports| {
                reports.recovery_supported
                    && reports.loaded
                    && reports.rows.iter().any(|row| row.plan_id == plan_id)
            })
    }

    fn report_recovery_offer(&self) -> Option<&ReportRecoveryCode> {
        let reports = self.view.as_ref()?.retained_reports.as_ref()?;
        let offer = reports.recovery_offer.as_ref()?;
        (self.selected_report.as_ref() == Some(&offer.plan_id)
            && self.report_recovery_candidate(&offer.plan_id)
            && reports.rows.iter().any(|row| {
                row.plan_id == offer.plan_id && row.report_digest == offer.report_digest
            }))
        .then_some(offer)
    }

    fn release_candidate(&self, plan_id: &str) -> bool {
        self.view
            .as_ref()
            .and_then(|view| view.retained_reports.as_ref())
            .is_some_and(|reports| {
                reports.release_supported
                    && reports.loaded
                    && reports.rows.iter().any(|row| row.plan_id == plan_id)
            })
    }

    fn release_approval(&self) -> Option<&ReportReleaseApproval> {
        let reports = self.view.as_ref()?.retained_reports.as_ref()?;
        let approval = reports.release_approval.as_ref()?;
        (self.selected_report.as_ref() == Some(&approval.plan_id)
            && self.release_candidate(&approval.plan_id)
            && reports.rows.iter().any(|row| {
                row.plan_id == approval.plan_id && row.report_digest == approval.report_digest
            }))
        .then_some(approval)
    }

    fn report_available(&self, plan_id: &str) -> bool {
        self.view
            .as_ref()
            .and_then(|view| view.retained_reports.as_ref())
            .is_some_and(|reports| {
                reports.loaded
                    && reports
                        .rows
                        .iter()
                        .any(|row| row.plan_id == plan_id && row.available)
            })
    }

    pub(super) fn draft_prompt(&self, context: &ContextRef) -> Result<String, String> {
        if self.context.as_ref() != Some(context)
            || !self.available
            || !self.open
            || !self.author_open
            || self.view.as_ref().is_none_or(|view| view.pending)
        {
            return Err("Open the current project's plan editor before drafting.".into());
        }
        plan_draft::prompt(&self.draft_goal, contains_noncontrol_visual_spoofing)
    }

    pub(super) fn draft_error(&mut self, error: String) {
        self.status = error;
    }

    fn load_draft(&mut self, context: &ContextRef) -> Result<(), &'static str> {
        let proposal = self
            .model_draft
            .as_ref()
            .and_then(|draft| draft.view(context))
            .filter(|draft| !draft.pending && !draft.tasks.is_empty())
            .ok_or("Review a completed draft in the current project first.")?;
        if self.draft.len() + proposal.tasks.len() > 32
            || proposal
                .tasks
                .iter()
                .any(|task| self.draft.iter().any(|existing| existing.id == task.id))
        {
            return Err("Keep the combined draft within 32 tasks and give each task a unique ID.");
        }
        let mut tasks = self.draft.clone();
        tasks.extend_from_slice(&proposal.tasks);
        if serde_json::json!({ "schema_version": 1, "tasks": &tasks })
            .to_string()
            .len()
            > 16 * 1024
        {
            return Err("Keep the combined draft within 16 KiB.");
        }
        self.draft = tasks;
        self.model_draft = None;
        Ok(())
    }

    pub(super) fn update(&mut self, host: &mut SharedHost, context: &ContextRef, event: Event) {
        if self.context.as_ref() != Some(context) || !self.available {
            return;
        }
        if self.view.as_ref().is_some_and(|view| view.pending) && !matches!(event, Event::Toggle) {
            return;
        }
        let mut action = None;
        self.status.clear();
        match event {
            Event::Toggle => {
                self.open = !self.open;
                if self.open
                    && self
                        .view
                        .as_ref()
                        .is_none_or(|view| !view.loaded && !view.pending)
                {
                    action = Some(Action::Catalog);
                }
            }
            Event::Catalog => action = Some(Action::Catalog),
            Event::ToggleReports => self.reports_open = !self.reports_open,
            Event::ListReports => {
                if self
                    .view
                    .as_ref()
                    .is_some_and(|view| view.retained_reports.is_some())
                {
                    action = Some(Action::ListReports);
                }
            }
            Event::SelectReport(id) => {
                self.selected_report = Some(id);
                self.release_consent = false;
                self.release_key = self.release_approval().map(|approval| {
                    (
                        approval.plan_id.clone(),
                        approval.report_digest.clone(),
                        approval.release_digest.clone(),
                    )
                });
            }
            Event::ReadReport(plan_id) => {
                if self.selected_report.as_ref() == Some(&plan_id)
                    && self.report_available(&plan_id)
                {
                    action = Some(Action::ReadReport { plan_id });
                }
            }
            Event::ReviewReportProcedure {
                plan_id,
                report_digest,
            } => {
                if self.selected_report.as_ref() == Some(&plan_id)
                    && self.report_available(&plan_id)
                    && self
                        .view
                        .as_ref()
                        .and_then(|view| view.retained_reports.as_ref())
                        .and_then(|reports| reports.report.as_ref())
                        .is_some_and(|report| {
                            report.plan_id == plan_id
                                && report.procedure_digest.as_ref() == Some(&report_digest)
                        })
                {
                    action = Some(Action::ReviewReportProcedure {
                        plan_id,
                        report_digest,
                    });
                }
            }
            Event::ExportReportRecovery(plan_id) => {
                if self.selected_report.as_ref() == Some(&plan_id)
                    && self.report_recovery_candidate(&plan_id)
                {
                    action = Some(Action::ExportReportRecovery { plan_id });
                }
            }
            Event::CancelReportRecovery(plan_id) => {
                if self
                    .report_recovery_offer()
                    .is_some_and(|offer| offer.plan_id == plan_id)
                {
                    action = Some(Action::CancelReportRecovery { plan_id });
                }
            }
            Event::ReportRecoveryInput(code) => {
                if self.report_recovery_supported() {
                    self.report_recovery_code = bounded(code, 32);
                }
            }
            Event::ClaimReportRecovery(code) => {
                if self.report_recovery_supported()
                    && context.project_id.is_some()
                    && code == self.report_recovery_code
                    && valid_recovery_code(&code)
                {
                    action = Some(Action::ClaimReportRecovery { code });
                }
            }
            Event::ReportRecoveryOfferText {
                plan_id,
                report_digest,
                code,
                action,
            } => {
                if self.report_recovery_offer().is_some_and(|offer| {
                    offer.plan_id == plan_id
                        && offer.report_digest == report_digest
                        && offer.code == code
                }) && !action.is_edit()
                {
                    self.report_recovery_content.perform(action);
                }
            }
            Event::PreviewReportRelease(plan_id) => {
                if self.selected_report.as_ref() == Some(&plan_id)
                    && self.release_candidate(&plan_id)
                {
                    action = Some(Action::PreviewReportRelease { plan_id });
                }
            }
            Event::ReportReleaseConsent {
                plan_id,
                report_digest,
                release_digest,
                value,
            } => {
                if self.release_approval().is_some_and(|approval| {
                    approval.plan_id == plan_id
                        && approval.report_digest == report_digest
                        && approval.release_digest == release_digest
                }) && self.release_key.as_ref()
                    == Some(&(plan_id, report_digest, release_digest))
                {
                    self.release_consent = value;
                }
            }
            Event::ReleaseReport {
                plan_id,
                release_digest,
            } => {
                if self.release_consent
                    && self.release_approval().is_some_and(|approval| {
                        approval.plan_id == plan_id
                            && approval.release_digest == release_digest
                            && self.release_key.as_ref()
                                == Some(&(
                                    approval.plan_id.clone(),
                                    approval.report_digest.clone(),
                                    approval.release_digest.clone(),
                                ))
                    })
                {
                    action = Some(Action::ReleaseReport {
                        plan_id,
                        release_digest,
                    });
                }
                self.release_consent = false;
            }
            Event::ReportText { plan_id, action } => {
                if self
                    .report_snapshot
                    .as_ref()
                    .is_some_and(|(id, _)| id == &plan_id)
                    && !action.is_edit()
                {
                    self.report_content.perform(action);
                }
            }
            Event::SelectPlan(id) => {
                self.selected_plan = Some(id);
                self.selected_node = None;
                self.selected_proposal = None;
                self.retirement_consent = false;
                self.retention_consent = false;
                self.retention_key = self
                    .report_retention()
                    .filter(|retention| retention.can_preview)
                    .and_then(|retention| {
                        retention.approval.as_ref().map(|approval| {
                            (
                                retention.plan_id.clone(),
                                approval.report_digest.clone(),
                                approval.retention_digest.clone(),
                            )
                        })
                    });
            }
            Event::Review(plan_id) => {
                if self.selected_plan.as_ref() == Some(&plan_id) {
                    action = Some(Action::Review { plan_id });
                }
            }
            Event::SelectNode(id) => self.selected_node = Some(id),
            Event::SelectProposal(id) => self.selected_proposal = Some(id),
            Event::ProposeRepair {
                plan_id,
                node_id,
                review,
            } => {
                action = self.repair_action(context, &plan_id, &node_id, &review);
            }
            Event::PrepareNode { plan_id, node_id } => {
                if self.can_prepare(context, &plan_id, &node_id) {
                    action = Some(Action::PrepareNode { plan_id, node_id });
                }
            }
            Event::Bind {
                plan_id,
                node_id,
                proposal_id,
                proposal_digest,
            } => {
                if self
                    .review()
                    .is_some_and(|review| review.plan_id == plan_id)
                    && self.selected_node.as_ref() == Some(&node_id)
                    && self.proposal().is_some_and(|proposal| {
                        proposal.proposal_id == proposal_id && proposal.digest == proposal_digest
                    })
                {
                    action = Some(Action::Bind {
                        plan_id,
                        node_id,
                        proposal_id,
                        proposal_digest,
                    });
                }
            }
            Event::Approve(selection_id) => {
                if self
                    .view
                    .as_ref()
                    .and_then(|view| view.binding.as_ref())
                    .is_some_and(|binding| {
                        binding.selection_id == selection_id
                            && self
                                .review()
                                .is_some_and(|review| review.plan_id == binding.plan_id)
                    })
                {
                    action = Some(Action::Approve { selection_id });
                }
            }
            Event::RetirementConsent {
                plan_id,
                digest,
                value,
            } => {
                if self.review().is_some_and(|review| {
                    review.plan_id == plan_id && review.retirement_digest.as_ref() == Some(&digest)
                }) {
                    self.retirement_consent = value;
                }
            }
            Event::Retire { plan_id, digest } => {
                if self.retirement_consent
                    && self.review().is_some_and(|review| {
                        review.plan_id == plan_id
                            && review.retirement_digest.as_ref() == Some(&digest)
                    })
                {
                    action = Some(Action::Retire { plan_id, digest });
                }
                self.retirement_consent = false;
            }
            Event::SealReport(plan_id) => {
                if self
                    .view
                    .as_ref()
                    .is_some_and(|view| view.binding.is_none())
                    && self
                        .report_retention()
                        .is_some_and(|retention| retention.plan_id == plan_id && retention.can_seal)
                {
                    action = Some(Action::SealReport { plan_id });
                }
            }
            Event::PreviewReportRetention(plan_id) => {
                if self
                    .view
                    .as_ref()
                    .is_some_and(|view| view.binding.is_none())
                    && self.report_retention().is_some_and(|retention| {
                        retention.plan_id == plan_id && retention.can_preview
                    })
                {
                    action = Some(Action::PreviewReportRetention { plan_id });
                }
            }
            Event::ReportRetentionConsent {
                plan_id,
                report_digest,
                retention_digest,
                value,
            } => {
                if self.report_retention().is_some_and(|retention| {
                    retention.can_preview
                        && retention.plan_id == plan_id
                        && retention.approval.as_ref().is_some_and(|approval| {
                            approval.report_digest == report_digest
                                && approval.retention_digest == retention_digest
                        })
                }) && self.retention_key.as_ref()
                    == Some(&(plan_id, report_digest, retention_digest))
                {
                    self.retention_consent = value;
                }
            }
            Event::RetireRetainingReport {
                plan_id,
                retention_digest,
            } => {
                if self.retention_consent
                    && self
                        .view
                        .as_ref()
                        .is_some_and(|view| view.binding.is_none())
                    && self.report_retention().is_some_and(|retention| {
                        retention.can_preview
                            && retention.plan_id == plan_id
                            && retention.approval.as_ref().is_some_and(|approval| {
                                approval.retention_digest == retention_digest
                                    && self.retention_key.as_ref()
                                        == Some(&(
                                            retention.plan_id.clone(),
                                            approval.report_digest.clone(),
                                            approval.retention_digest.clone(),
                                        ))
                            })
                    })
                {
                    action = Some(Action::RetireRetainingReport {
                        plan_id,
                        retention_digest,
                    });
                }
                self.retention_consent = false;
            }
            Event::ToggleTransfer => self.transfer_open = !self.transfer_open,
            Event::Destination(value) => self.destination = bounded(value, 2048),
            Event::Export {
                plan_id,
                receiver_address,
            } => {
                if self
                    .review()
                    .is_some_and(|review| review.plan_id == plan_id)
                    && self.destination == receiver_address
                {
                    action = Some(Action::Export {
                        plan_id,
                        receiver_address,
                    });
                }
            }
            Event::TransferCode(value) => self.transfer_code = bounded(value, 128),
            Event::Claim(code) => {
                if self.transfer_code == code {
                    action = Some(Action::Claim { code });
                }
            }
            Event::ToggleAuthor => self.author_open = !self.author_open,
            Event::ToggleRecovery => self.recovery_open = !self.recovery_open,
            Event::ExportRecovery(plan_id) => {
                if self
                    .view
                    .as_ref()
                    .is_some_and(|view| view.plan_recovery.is_some())
                    && self
                        .review()
                        .is_some_and(|review| review.plan_id == plan_id)
                {
                    action = Some(Action::ExportRecovery { plan_id });
                }
            }
            Event::CancelRecovery(plan_id) => {
                if self
                    .recovery_offer()
                    .is_some_and(|offer| offer.plan_id == plan_id)
                {
                    action = Some(Action::CancelRecovery { plan_id });
                }
            }
            Event::RecoveryCode(code) => self.recovery_code = bounded(code, 32),
            Event::ClaimRecovery(code) => {
                if self
                    .view
                    .as_ref()
                    .is_some_and(|view| view.plan_recovery.is_some())
                    && context.project_id.is_some()
                    && code == self.recovery_code
                    && valid_recovery_code(&code)
                {
                    action = Some(Action::ClaimRecovery { code });
                }
            }
            Event::RecoveryOfferText {
                plan_id,
                code,
                action,
            } => {
                if self
                    .recovery_offer()
                    .is_some_and(|offer| offer.plan_id == plan_id && offer.code == code)
                    && !action.is_edit()
                {
                    self.recovery_offer_content.perform(action);
                }
            }
            Event::DraftGoal(value) => self.draft_goal = bounded(value, 4096),
            Event::DraftWithEva => {}
            Event::LoadDraft if self.author_open => {
                self.status = self.load_draft(context).map_or_else(str::to_owned, |()| {
                    "Draft loaded for editing. Save the plan when ready.".into()
                });
            }
            Event::LoadDraft => {}
            Event::TaskId(value) => self.task_id = bounded(value, 128),
            Event::Role(value) if ROLES.contains(&value.as_str()) => self.role = value,
            Event::Role(_) => {}
            Event::Goal(value) => self.goal = bounded(value, 4096),
            Event::Dependencies(value) => self.dependencies = bounded(value, 4096),
            Event::AddTask => {
                let id = self.task_id.trim();
                let description = self.goal.trim();
                if self.draft.len() >= 32
                    || id.is_empty()
                    || description.is_empty()
                    || self.draft.iter().any(|task| task.id == id)
                {
                    self.status =
                        "Give each task a unique ID and a goal, within the 32-task limit.".into();
                } else {
                    self.draft.push(DraftTask {
                        id: id.into(),
                        role: self.role.clone(),
                        description: description.into(),
                        dependencies: self
                            .dependencies
                            .split(',')
                            .map(str::trim)
                            .filter(|id| !id.is_empty())
                            .map(str::to_owned)
                            .collect(),
                    });
                    self.clear_editor();
                }
            }
            Event::RemoveTask => {
                self.draft.pop();
            }
            Event::Save => {
                action = Some(Action::Create {
                    tasks: self.draft.clone(),
                })
            }
        }
        if let Some(action) = action {
            if let Err(error) = self.model.begin(host, context.clone(), action) {
                self.status = error;
            }
        }
        self.sync(host, Some(context), Instant::now(), true);
    }

    pub(super) fn element<'a>(
        &'a self,
        context: &'a ContextRef,
        dialogue_pending: bool,
    ) -> Option<Element<'a, Message>> {
        if !self.available || self.context.as_ref() != Some(context) {
            return None;
        }
        let mut body = column![control(
            if self.open {
                "Close project plans"
            } else {
                "Project plans"
            },
            Event::Toggle,
            context,
            true
        )]
        .spacing(6);
        if !self.open {
            return Some(body.into());
        }
        let Some(view) = &self.view else {
            return Some(body.into());
        };
        let enabled = !view.pending;
        let plans = view
            .rows
            .iter()
            .map(|row| Choice {
                id: row.plan_id.clone(),
                label: format!("{} · {} · {}", row.label, row.state, row.plan_id),
            })
            .collect();
        body = body
            .push(control("Refresh plans", Event::Catalog, context, enabled))
            .push(picker(
                "Saved plan",
                plans,
                self.selected_plan.as_deref(),
                Event::SelectPlan,
                context,
                enabled,
            ))
            .push(control(
                "Review plan",
                Event::Review(self.selected_plan.clone().unwrap_or_default()),
                context,
                enabled
                    && self
                        .selected_plan
                        .as_ref()
                        .is_some_and(|id| view.rows.iter().any(|row| &row.plan_id == id)),
            ));
        let status = if !self.status.is_empty() {
            self.status.as_str()
        } else if view.loaded && view.rows.is_empty() && view.status.is_empty() {
            "No saved plans in this project."
        } else {
            view.status.as_str()
        };
        if !status.is_empty() {
            body = body.push(text(status).size(11));
        }
        if let Some(reports) = &view.retained_reports {
            body = body.push(control(
                if self.reports_open {
                    "Close retained reports"
                } else {
                    "Retained reports"
                },
                Event::ToggleReports,
                context,
                enabled,
            ));
            if self.reports_open {
                let choices = reports
                    .rows
                    .iter()
                    .map(|report| Choice {
                        id: report.plan_id.clone(),
                        label: if report.available {
                            report.plan_id.clone()
                        } else {
                            format!("{} · unavailable", report.plan_id)
                        },
                    })
                    .collect();
                body = body
                    .push(control(
                        "Load retained reports",
                        Event::ListReports,
                        context,
                        enabled,
                    ))
                    .push(picker(
                        "Retained plan report",
                        choices,
                        self.selected_report.as_deref(),
                        Event::SelectReport,
                        context,
                        enabled && reports.loaded,
                    ))
                    .push(control(
                        "Read retained report",
                        Event::ReadReport(self.selected_report.clone().unwrap_or_default()),
                        context,
                        enabled
                            && self
                                .selected_report
                                .as_ref()
                                .is_some_and(|id| self.report_available(id)),
                    ));
                if reports.release_supported {
                    body = body.push(control(
                        "Preview access release",
                        Event::PreviewReportRelease(
                            self.selected_report.clone().unwrap_or_default(),
                        ),
                        context,
                        enabled
                            && self
                                .selected_report
                                .as_ref()
                                .is_some_and(|id| self.release_candidate(id)),
                    ));
                    if let Some(approval) = self.release_approval() {
                        let scope = context.clone();
                        let plan_id = approval.plan_id.clone();
                        let report_digest = approval.report_digest.clone();
                        let release_digest = approval.release_digest.clone();
                        let consent = checkbox(self.release_consent)
                            .label("Confirm release of report access")
                            .on_toggle_maybe(enabled.then_some(move |value| {
                                message(
                                    Event::ReportReleaseConsent {
                                        plan_id: plan_id.clone(),
                                        report_digest: report_digest.clone(),
                                        release_digest: release_digest.clone(),
                                        value,
                                    },
                                    &scope,
                                )
                            }));
                        body = body
                            .push(text("Report SHA-256").size(11))
                            .push(
                                text(&approval.report_digest)
                                    .font(iced::Font::MONOSPACE)
                                    .size(10),
                            )
                            .push(crate::widget_identity_scope::scope_key(
                                (
                                    context.clone(),
                                    approval.plan_id.clone(),
                                    approval.report_digest.clone(),
                                    approval.release_digest.clone(),
                                ),
                                consent,
                            ))
                            .push(control(
                                "Release access",
                                Event::ReleaseReport {
                                    plan_id: approval.plan_id.clone(),
                                    release_digest: approval.release_digest.clone(),
                                },
                                context,
                                enabled && self.release_consent,
                            ));
                    }
                }
                if reports.recovery_supported {
                    body = body
                        .push(text("Report access recovery").size(12))
                        .push(text("Use this code after the original window disconnects.").size(11))
                        .push(control(
                            "Create report recovery code",
                            Event::ExportReportRecovery(
                                self.selected_report.clone().unwrap_or_default(),
                            ),
                            context,
                            enabled
                                && self
                                    .selected_report
                                    .as_ref()
                                    .is_some_and(|id| self.report_recovery_candidate(id)),
                        ));
                    if let Some(offer) = self.report_recovery_offer() {
                        let editor = text_editor(&self.report_recovery_content)
                            .font(iced::Font::MONOSPACE)
                            .size(13)
                            .height(48);
                        let editor = if enabled {
                            let scope = context.clone();
                            let plan_id = offer.plan_id.clone();
                            let report_digest = offer.report_digest.clone();
                            let code = offer.code.clone();
                            editor.on_action(move |action| {
                                message(
                                    Event::ReportRecoveryOfferText {
                                        plan_id: plan_id.clone(),
                                        report_digest: report_digest.clone(),
                                        code: code.clone(),
                                        action,
                                    },
                                    &scope,
                                )
                            })
                        } else {
                            editor
                        };
                        body = body
                            .push(text("Saved report access recovery code").size(11))
                            .push(crate::widget_identity_scope::scope_key(
                                (
                                    context.clone(),
                                    offer.plan_id.clone(),
                                    offer.report_digest.clone(),
                                    offer.code.clone(),
                                ),
                                editor,
                            ))
                            .push(control(
                                "Cancel report recovery code",
                                Event::CancelReportRecovery(offer.plan_id.clone()),
                                context,
                                enabled,
                            ));
                    }
                    body = body
                        .push(input(
                            "Report access recovery code",
                            &self.report_recovery_code,
                            Event::ReportRecoveryInput,
                            context,
                            enabled,
                        ))
                        .push(control(
                            "Recover report access",
                            Event::ClaimReportRecovery(self.report_recovery_code.clone()),
                            context,
                            enabled
                                && context.project_id.is_some()
                                && valid_recovery_code(&self.report_recovery_code),
                        ));
                }
                if reports.loaded && reports.rows.is_empty() && reports.status.is_empty() {
                    body = body.push(text("No retained reports in this pane.").size(11));
                } else if !reports.status.is_empty() {
                    body = body.push(text(&reports.status).size(11));
                }
                if let Some(report) = &reports.report {
                    if let Some(digest) = &report.procedure_digest {
                        body = body
                            .push(control(
                                "Review as Procedure",
                                Event::ReviewReportProcedure {
                                    plan_id: report.plan_id.clone(),
                                    report_digest: digest.clone(),
                                },
                                context,
                                enabled
                                    && self.selected_report.as_ref() == Some(&report.plan_id)
                                    && self.report_available(&report.plan_id),
                            ))
                            .push(text("Review first; Remember separately.").size(11));
                    }
                    let editor = text_editor(&self.report_content)
                        .placeholder("Retained report contents")
                        .font(iced::Font::MONOSPACE)
                        .size(11)
                        .height(240);
                    let editor = if enabled {
                        let scope = context.clone();
                        let plan_id = report.plan_id.clone();
                        editor.on_action(move |action| {
                            message(
                                Event::ReportText {
                                    plan_id: plan_id.clone(),
                                    action,
                                },
                                &scope,
                            )
                        })
                    } else {
                        editor
                    };
                    body = body
                        .push(text(format!("Report {}", report.plan_id)).size(12))
                        .push(crate::widget_identity_scope::scope_key(
                            (context.clone(), report.plan_id.clone()),
                            editor,
                        ));
                }
            }
        }
        let review = self.review();
        let binding = view
            .binding
            .as_ref()
            .filter(|binding| review.is_some_and(|review| review.plan_id == binding.plan_id));
        if let Some(review) = review {
            let mut graph = column![text("Plan review").size(12)].spacing(5);
            let repair_review = serde_json::to_string(review).expect("plan repair review");
            for node in &review.nodes {
                graph = graph.push(text(format!("{} · {}", node.node_id, node.state)).size(12));
                if let Some(label) = review.prepared_goal_label(node) {
                    graph = graph.push(text(label).size(11));
                }
                if let Some(failure) = review.repair_failure(node) {
                    graph = graph.push(
                        text(format!(
                            "Validation attempt {} failed (exit {})",
                            failure.validation_attempt, failure.exit_code
                        ))
                        .size(11),
                    );
                }
                if view.repair_supported && review.can_propose_repair(node) {
                    graph = graph.push(control(
                        "Prepare repair proposal",
                        Event::ProposeRepair {
                            plan_id: review.plan_id.clone(),
                            node_id: node.node_id.clone(),
                            review: repair_review.clone(),
                        },
                        context,
                        enabled && self.can_repair(context, &review.plan_id, &node.node_id),
                    ));
                }
                if let Some(task) = review.graph["tasks"].as_array().and_then(|tasks| {
                    tasks
                        .iter()
                        .find(|task| task["id"].as_str() == Some(node.node_id.as_str()))
                }) {
                    if let Some(description) = task["description"].as_str() {
                        graph = graph.push(text(description).size(11));
                    }
                    if let Some(role) = task["role"].as_str() {
                        graph = graph.push(text(role).size(11));
                    }
                    if let Some(dependencies) = task["dependencies"]
                        .as_array()
                        .filter(|rows| !rows.is_empty())
                    {
                        graph = graph.push(
                            text(format!(
                                "Depends on {}",
                                dependencies
                                    .iter()
                                    .filter_map(|value| value.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ))
                            .size(11),
                        );
                    }
                }
                if let Some(proof) = &node.proof {
                    graph = graph.push(
                        text(serde_json::to_string_pretty(proof).expect("plan evidence"))
                            .font(iced::Font::MONOSPACE)
                            .size(10),
                    );
                }
            }
            body = body.push(scrollable(graph).height(160));
            let nodes = review
                .nodes
                .iter()
                .filter(|node| node.state == "ready")
                .map(|node| Choice {
                    id: node.node_id.clone(),
                    label: node.node_id.clone(),
                })
                .collect::<Vec<_>>();
            let has_nodes = !nodes.is_empty();
            if has_nodes
                && (view.preparation_supported && binding.is_none_or(|binding| binding.prepared)
                    || binding.is_none() && !view.proposals.is_empty())
            {
                body = body.push(picker(
                    "Ready plan node",
                    nodes,
                    self.selected_node.as_deref(),
                    Event::SelectNode,
                    context,
                    enabled,
                ));
                if view.preparation_supported {
                    let node_id = self.selected_node.clone().unwrap_or_default();
                    body = body.push(control(
                        "Prepare task draft",
                        Event::PrepareNode {
                            plan_id: review.plan_id.clone(),
                            node_id: node_id.clone(),
                        },
                        context,
                        enabled && self.can_prepare(context, &review.plan_id, &node_id),
                    ));
                }
            }
            if let Some(binding) = binding {
                body = body
                    .push(
                        text(format!(
                            "{} {}",
                            if binding.prepared {
                                "Prepared task draft for"
                            } else {
                                "Bound to"
                            },
                            binding.node_id
                        ))
                        .size(12),
                    )
                    .push(scrollable(text(&binding.text).size(11)).height(90))
                    .push(control(
                        "Approve task for this node",
                        Event::Approve(binding.selection_id.clone()),
                        context,
                        enabled,
                    ));
            } else if has_nodes && !view.proposals.is_empty() {
                let choose = enabled;
                let proposals = view
                    .proposals
                    .iter()
                    .map(|proposal| Choice {
                        id: proposal.proposal_id.clone(),
                        label: proposal.title.clone(),
                    })
                    .collect();
                body = body.push(picker(
                    "Eva task suggestion",
                    proposals,
                    self.selected_proposal.as_deref(),
                    Event::SelectProposal,
                    context,
                    choose,
                ));
                if let Some(proposal) = self.proposal() {
                    body = body.push(scrollable(text(&proposal.text).size(11)).height(90));
                }
                body = body.push(control(
                    "Bind suggestion",
                    Event::Bind {
                        plan_id: review.plan_id.clone(),
                        node_id: self.selected_node.clone().unwrap_or_default(),
                        proposal_id: self
                            .proposal()
                            .map_or_else(String::new, |proposal| proposal.proposal_id.clone()),
                        proposal_digest: self
                            .proposal()
                            .map_or_else(String::new, |proposal| proposal.digest.clone()),
                    },
                    context,
                    choose && self.selected_node.is_some() && self.proposal().is_some(),
                ));
            }
            if let Some(digest) = review
                .retirement_digest
                .as_ref()
                .filter(|_| binding.is_none())
            {
                let scope = context.clone();
                let plan_id = review.plan_id.clone();
                let observed_digest = digest.clone();
                let consent = checkbox(self.retirement_consent)
                    .label("Confirm retirement of reviewed plan")
                    .on_toggle_maybe(enabled.then_some(move |value| {
                        message(
                            Event::RetirementConsent {
                                plan_id: plan_id.clone(),
                                digest: observed_digest.clone(),
                                value,
                            },
                            &scope,
                        )
                    }));
                body = body
                    .push(crate::widget_identity_scope::scope_key(
                        (context.clone(), review.plan_id.clone(), digest.clone()),
                        consent,
                    ))
                    .push(control(
                        "Retire plan",
                        Event::Retire {
                            plan_id: review.plan_id.clone(),
                            digest: digest.clone(),
                        },
                        context,
                        enabled && self.retirement_consent,
                    ));
            }
            if let Some(retention) = self.report_retention() {
                body = body.push(
                    row![
                        control(
                            "Seal report",
                            Event::SealReport(retention.plan_id.clone()),
                            context,
                            enabled && binding.is_none() && retention.can_seal
                        ),
                        control(
                            "Preview report retention",
                            Event::PreviewReportRetention(retention.plan_id.clone()),
                            context,
                            enabled && binding.is_none() && retention.can_preview
                        ),
                    ]
                    .spacing(5)
                    .wrap(),
                );
                if let Some(approval) = &retention.approval {
                    let scope = context.clone();
                    let plan_id = retention.plan_id.clone();
                    let report_digest = approval.report_digest.clone();
                    let retention_digest = approval.retention_digest.clone();
                    let consent = checkbox(self.retention_consent)
                        .label("Confirm report retention")
                        .on_toggle_maybe(
                            (enabled && binding.is_none() && retention.can_preview).then_some(
                                move |value| {
                                    message(
                                        Event::ReportRetentionConsent {
                                            plan_id: plan_id.clone(),
                                            report_digest: report_digest.clone(),
                                            retention_digest: retention_digest.clone(),
                                            value,
                                        },
                                        &scope,
                                    )
                                },
                            ),
                        );
                    body = body
                        .push(text("Report SHA-256").size(11))
                        .push(
                            text(&approval.report_digest)
                                .font(iced::Font::MONOSPACE)
                                .size(10),
                        )
                        .push(crate::widget_identity_scope::scope_key(
                            (
                                context.clone(),
                                retention.plan_id.clone(),
                                approval.report_digest.clone(),
                                approval.retention_digest.clone(),
                            ),
                            consent,
                        ))
                        .push(control(
                            "Retire and retain report",
                            Event::RetireRetainingReport {
                                plan_id: retention.plan_id.clone(),
                                retention_digest: approval.retention_digest.clone(),
                            },
                            context,
                            enabled
                                && binding.is_none()
                                && retention.can_preview
                                && self.retention_consent,
                        ));
                }
            }
        }
        if view.plan_recovery.is_some() {
            body = body.push(control(
                if self.recovery_open {
                    "Close plan recovery"
                } else {
                    "Plan recovery"
                },
                Event::ToggleRecovery,
                context,
                enabled,
            ));
            if self.recovery_open {
                body = body
                    .push(text("Use this code after the owning pane disconnects.").size(11))
                    .push(control(
                        "Create recovery code",
                        Event::ExportRecovery(
                            review.map_or_else(String::new, |review| review.plan_id.clone()),
                        ),
                        context,
                        enabled && review.is_some(),
                    ));
                if let Some(offer) = self.recovery_offer() {
                    let editor = text_editor(&self.recovery_offer_content)
                        .font(iced::Font::MONOSPACE)
                        .size(13)
                        .height(48);
                    let editor = if enabled {
                        let scope = context.clone();
                        let plan_id = offer.plan_id.clone();
                        let code = offer.code.clone();
                        editor.on_action(move |action| {
                            message(
                                Event::RecoveryOfferText {
                                    plan_id: plan_id.clone(),
                                    code: code.clone(),
                                    action,
                                },
                                &scope,
                            )
                        })
                    } else {
                        editor
                    };
                    body = body
                        .push(text("Saved recovery code").size(11))
                        .push(crate::widget_identity_scope::scope_key(
                            (context.clone(), offer.plan_id.clone(), offer.code.clone()),
                            editor,
                        ))
                        .push(control(
                            "Cancel recovery code",
                            Event::CancelRecovery(offer.plan_id.clone()),
                            context,
                            enabled,
                        ));
                }
                body = body
                    .push(input(
                        "Recovery code",
                        &self.recovery_code,
                        Event::RecoveryCode,
                        context,
                        enabled,
                    ))
                    .push(control(
                        "Recover plan",
                        Event::ClaimRecovery(self.recovery_code.clone()),
                        context,
                        enabled
                            && context.project_id.is_some()
                            && valid_recovery_code(&self.recovery_code),
                    ));
            }
        }
        body = body.push(control(
            if self.transfer_open {
                "Close plan transfer"
            } else {
                "Transfer plan control"
            },
            Event::ToggleTransfer,
            context,
            enabled,
        ));
        if self.transfer_open {
            body = body
                .push(text("Plan receiver address").size(11))
                .push(
                    text(&view.receiver_address)
                        .font(iced::Font::MONOSPACE)
                        .size(10),
                )
                .push(copy_control(
                    "Copy receiver address",
                    CopyKind::ReceiverAddress,
                    context,
                    enabled,
                ))
                .push(input(
                    "Destination pane address",
                    &self.destination,
                    Event::Destination,
                    context,
                    enabled,
                ))
                .push(control(
                    "Create plan transfer code",
                    Event::Export {
                        plan_id: review.map_or_else(String::new, |review| review.plan_id.clone()),
                        receiver_address: self.destination.clone(),
                    },
                    context,
                    enabled && review.is_some() && !self.destination.trim().is_empty(),
                ));
            if let Some(offer) = view
                .transfer
                .as_ref()
                .filter(|offer| review.is_some_and(|review| review.plan_id == offer.plan_id))
            {
                body = body
                    .push(text("Plan transfer offer code").size(11))
                    .push(text(&offer.code).font(iced::Font::MONOSPACE).size(11))
                    .push(copy_control(
                        "Copy transfer code",
                        CopyKind::Offer,
                        context,
                        enabled,
                    ));
            }
            body = body
                .push(input(
                    "Plan transfer code",
                    &self.transfer_code,
                    Event::TransferCode,
                    context,
                    enabled,
                ))
                .push(control(
                    "Claim plan",
                    Event::Claim(self.transfer_code.clone()),
                    context,
                    enabled && !self.transfer_code.trim().is_empty(),
                ));
        }
        body = body.push(control(
            if self.author_open {
                "Close plan author"
            } else {
                "Author a plan"
            },
            Event::ToggleAuthor,
            context,
            enabled,
        ));
        if self.author_open {
            body = body
                .push(input(
                    "Describe the plan you want",
                    &self.draft_goal,
                    Event::DraftGoal,
                    context,
                    enabled && !dialogue_pending,
                ))
                .push(control(
                    "Draft with Eva",
                    Event::DraftWithEva,
                    context,
                    enabled && !dialogue_pending && !self.draft_goal.trim().is_empty(),
                ));
            if let Some(preview) = self
                .model_draft
                .as_ref()
                .and_then(|draft| draft.view(context))
            {
                body = body.push(text(preview.status).size(11));
                for task in &preview.tasks {
                    body = body.push(
                        text(format!(
                            "{} · {} · {}",
                            task.id, task.role, task.description
                        ))
                        .size(11),
                    );
                    if !task.dependencies.is_empty() {
                        body = body.push(
                            text(format!("Depends on {}", task.dependencies.join(", "))).size(11),
                        );
                    }
                }
                if !preview.tasks.is_empty() {
                    body = body.push(control(
                        "Load draft for editing",
                        Event::LoadDraft,
                        context,
                        enabled,
                    ));
                }
            }
            for task in &self.draft {
                body = body.push(
                    text(format!(
                        "{} · {} · {}",
                        task.id, task.role, task.description
                    ))
                    .size(11),
                );
                if !task.dependencies.is_empty() {
                    body = body.push(
                        text(format!("Depends on {}", task.dependencies.join(", "))).size(11),
                    );
                }
            }
            let roles = ROLES
                .iter()
                .map(|role| Choice {
                    id: (*role).into(),
                    label: (*role).into(),
                })
                .collect();
            body = body
                .push(input(
                    "Plan task ID",
                    &self.task_id,
                    Event::TaskId,
                    context,
                    enabled,
                ))
                .push(picker(
                    "Plan task role",
                    roles,
                    Some(&self.role),
                    Event::Role,
                    context,
                    enabled,
                ))
                .push(input(
                    "Plan task goal",
                    &self.goal,
                    Event::Goal,
                    context,
                    enabled,
                ))
                .push(input(
                    "Plan dependencies",
                    &self.dependencies,
                    Event::Dependencies,
                    context,
                    enabled,
                ))
                .push(
                    row![
                        control(
                            "Add task",
                            Event::AddTask,
                            context,
                            enabled
                                && self.draft.len() < 32
                                && !self.task_id.trim().is_empty()
                                && !self.goal.trim().is_empty()
                        ),
                        control(
                            "Remove last task",
                            Event::RemoveTask,
                            context,
                            enabled && !self.draft.is_empty()
                        )
                    ]
                    .spacing(5)
                    .wrap(),
                );
            let unfinished = [&self.task_id, &self.goal, &self.dependencies]
                .iter()
                .any(|value| !value.trim().is_empty());
            body = body.push(control(
                "Save plan",
                Event::Save,
                context,
                enabled && view.loaded && !self.draft.is_empty() && !unfinished,
            ));
        }
        Some(container(body).width(Length::Fill).into())
    }
}

fn bounded(value: String, bytes: usize) -> String {
    if value.len() <= bytes {
        return value;
    }
    let end = value
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index <= bytes)
        .last()
        .unwrap_or(0);
    value[..end].into()
}

fn valid_recovery_code(code: &str) -> bool {
    code.len() == 32
        && code
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn message(event: Event, context: &ContextRef) -> Message {
    Message::Eva(EvaEvent::Plans(event, context.clone()))
}
fn control<'a>(
    label: &'a str,
    event: Event,
    context: &ContextRef,
    enabled: bool,
) -> Element<'a, Message> {
    let identity = (context.clone(), event.clone());
    crate::widget_identity_scope::scope_key(
        identity,
        companion_button(text(label)).on_press_maybe(enabled.then(|| message(event, context))),
    )
}
fn copy_control<'a>(
    label: &'a str,
    kind: CopyKind,
    context: &ContextRef,
    enabled: bool,
) -> Element<'a, Message> {
    crate::widget_identity_scope::scope_key(
        (context.clone(), kind),
        companion_button(text(label)).on_press_maybe(
            enabled.then(|| Message::Eva(EvaEvent::PlanCopy(kind, context.clone()))),
        ),
    )
}
fn input<'a>(
    label: &'a str,
    value: &'a str,
    event: fn(String) -> Event,
    context: &ContextRef,
    enabled: bool,
) -> Element<'a, Message> {
    let scope = context.clone();
    let content = column![
        text(label).size(11),
        text_input("", value)
            .size(12)
            .on_input_maybe(enabled.then_some(move |value| message(event(value), &scope)))
    ]
    .spacing(3);
    crate::widget_identity_scope::scope_key((context.clone(), label.to_owned()), content)
}
fn picker<'a>(
    label: &'a str,
    choices: Vec<Choice>,
    selected: Option<&str>,
    event: fn(String) -> Event,
    context: &ContextRef,
    enabled: bool,
) -> Element<'a, Message> {
    let selected = choices
        .iter()
        .find(|choice| Some(choice.id.as_str()) == selected)
        .cloned();
    if !enabled {
        return crate::widget_identity_scope::scope_key(
            (context.clone(), label.to_owned()),
            column![
                text(label).size(11),
                text(selected.map_or_else(|| "Choose".to_owned(), |choice| choice.label)).size(12)
            ]
            .spacing(3),
        );
    }
    let scope = context.clone();
    let content = column![
        text(label).size(11),
        pick_list(choices, selected, move |choice: Choice| message(
            event(choice.id),
            &scope
        ))
        .placeholder("Choose")
        .text_size(12)
    ]
    .spacing(3);
    crate::widget_identity_scope::scope_key((context.clone(), label.to_owned()), content)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn context(revision: u64) -> ContextRef {
        ContextRef {
            host_id: "frost".into(),
            pane_id: "pane-1".into(),
            task_id: None,
            project_id: Some("project".into()),
            revision,
        }
    }
    #[test]
    fn scope_revision_change_clears_transfer_and_approval_inputs() {
        let mut plans = Plans::default();
        plans.adopt_scope(Some(&context(1)));
        plans.open = true;
        plans.destination = "old receiver".into();
        plans.transfer_code = "old code".into();
        plans.selected_plan = Some("old plan".into());
        plans.selected_node = Some("old node".into());
        plans.retirement_consent = true;
        plans.retention_consent = true;
        plans.release_consent = true;
        plans.recovery_code = "a".repeat(32);
        plans.report_recovery_code = "b".repeat(32);
        plans.release_key = Some(("old plan".into(), "a".repeat(64), "b".repeat(64)));
        plans.retention_key = Some(("old plan".into(), "a".repeat(64), "b".repeat(64)));
        plans.task_id = "unsent".into();
        plans.goal = "Keep this draft goal".into();
        plans.draft.push(DraftTask {
            id: "old".into(),
            role: "coding".into(),
            description: "old scope".into(),
            dependencies: vec![],
        });
        plans.clear_authority();
        plans.adopt_scope(Some(&context(2)));
        assert!(plans.open);
        assert!(plans.destination.is_empty() && plans.transfer_code.is_empty());
        assert!(plans.selected_plan.is_none() && plans.selected_node.is_none());
        assert!(!plans.retirement_consent);
        assert!(!plans.retention_consent && plans.retention_key.is_none());
        assert!(!plans.release_consent && plans.release_key.is_none());
        assert!(plans.recovery_code.is_empty() && plans.recovery_snapshot.is_none());
        assert!(plans.report_recovery_code.is_empty() && plans.report_recovery_snapshot.is_none());
        assert_eq!(plans.draft.len(), 1);
        assert_eq!(plans.task_id, "unsent");
        assert_eq!(plans.goal, "Keep this draft goal");
        assert!(plans.copy(CopyKind::ReceiverAddress, &context(1)).is_none());
        let mut other = context(3);
        other.project_id = Some("other-project".into());
        plans.adopt_scope(Some(&other));
        assert!(plans.draft.is_empty() && plans.task_id.is_empty() && plans.goal.is_empty());
    }
    #[test]
    fn bounded_editor_keeps_utf8_and_omits_capabilities_from_diagnostics() {
        assert_eq!(bounded("a中文".into(), 5), "a中");
        assert!(
            !format!("{:?}", Event::TransferCode("private-code".into())).contains("private-code")
        );
    }

    #[test]
    fn generated_plan_stays_in_preview_until_loaded_into_the_current_builder() {
        let mut plans = Plans::default();
        let scope = context(1);
        plans.adopt_scope(Some(&scope));
        plans.draft.push(DraftTask {
            id: "manual".into(),
            role: "coding".into(),
            description: "Keep the existing authored task".into(),
            dependencies: vec![],
        });
        let mut draft = PlanDraft::pending(scope.clone(), "turn".into());
        assert_eq!(
            draft.finish(
                &scope,
                "turn",
                Some(r#"{"tasks":[{"id":"review","role":"review","description":"Inspect the artifact","dependencies":[]}]}"#),
                contains_noncontrol_visual_spoofing,
            ),
            Some("Dependency draft ready for review."),
        );
        plans.model_draft = Some(draft);
        assert!(plans.load_draft(&context(2)).is_err());
        assert_eq!(plans.draft.len(), 1);
        plans.load_draft(&scope).unwrap();
        assert_eq!(plans.draft[0].id, "manual");
        assert_eq!(plans.draft[1].id, "review");
        assert!(plans.saved_plan.is_none() && plans.model_draft.is_none());
        assert!(plans.load_draft(&scope).is_err());
    }
    #[test]
    fn preparation_is_explicit_current_ready_only_and_does_not_author_a_task() {
        let scope = context(1);
        let mut plans = Plans::default();
        plans.adopt_scope(Some(&scope));
        plans.available = true;
        plans.open = true;
        plans.selected_plan = Some("plan".into());
        plans.selected_node = Some("ready".into());
        plans.view = Some(View {
            project_id: "project".into(),
            rows: vec![],
            loaded: true,
            pending: false,
            preparation_supported: true,
            repair_supported: true,
            status: String::new(),
            saved_plan: None,
            review: Some(Review {
                plan_id: "plan".into(),
                graph: serde_json::json!({"tasks":[]}),
                nodes: vec![companion_host::PlanNodeView {
                    node_id: "ready".into(),
                    operation_id: None,
                    state: "ready".into(),
                    proof: None,
                }],
                prepared_goal_checks: vec![],
                repair_failures: None,
                retirement_digest: None,
            }),
            proposals: vec![],
            binding: None,
            receiver_address: String::new(),
            transfer: None,
            plan_recovery: None,
            retained_reports: None,
            report_retention: None,
        });
        assert!(plans.can_prepare(&scope, "plan", "ready"));
        assert!(plans.draft.is_empty() && plans.saved_plan.is_none());
        assert!(!plans.can_prepare(&context(2), "plan", "ready"));
        assert!(!plans.can_prepare(&scope, "other-plan", "ready"));
        assert!(!plans.can_prepare(&scope, "plan", "other-node"));
        for state in ["blocked", "in_flight", "completed", "failed", "unknown"] {
            plans.view.as_mut().unwrap().review.as_mut().unwrap().nodes[0].state = state.into();
            assert!(!plans.can_prepare(&scope, "plan", "ready"));
        }
        plans.view.as_mut().unwrap().review.as_mut().unwrap().nodes[0].state = "ready".into();
        plans.view.as_mut().unwrap().preparation_supported = false;
        assert!(!plans.can_prepare(&scope, "plan", "ready"));
        plans.view.as_mut().unwrap().preparation_supported = true;
        plans.view.as_mut().unwrap().pending = true;
        assert!(!plans.can_prepare(&scope, "plan", "ready"));
        plans.view.as_mut().unwrap().pending = false;
        plans.open = false;
        assert!(!plans.can_prepare(&scope, "plan", "ready"));
    }
    #[test]
    fn repair_requires_current_review_capability_and_explicit_separate_action() {
        let scope = context(1);
        let mut plans = Plans::default();
        plans.adopt_scope(Some(&scope));
        plans.available = true;
        plans.open = true;
        plans.selected_plan = Some("plan".into());
        plans.selected_node = Some("ready".into());
        plans.view = Some(View {
            project_id: "project".into(),
            rows: vec![],
            loaded: true,
            pending: false,
            preparation_supported: true,
            repair_supported: true,
            status: String::new(),
            saved_plan: None,
            review: Some(Review {
                plan_id: "plan".into(),
                graph: serde_json::json!({"tasks":[]}),
                nodes: vec![companion_host::PlanNodeView {
                    node_id: "ready".into(),
                    operation_id: None,
                    state: "ready".into(),
                    proof: None,
                }],
                prepared_goal_checks: vec![],
                repair_failures: None,
                retirement_digest: None,
            }),
            proposals: vec![],
            binding: None,
            receiver_address: String::new(),
            transfer: None,
            plan_recovery: None,
            retained_reports: None,
            report_retention: None,
        });
        assert!(!plans.can_repair(&scope, "plan", "ready"));
        let node = &mut plans.view.as_mut().unwrap().review.as_mut().unwrap().nodes[0];
        node.state = "failed".into();
        node.operation_id = Some("operation".into());
        node.proof = Some(companion_host::PlanOperationProof {
            origin: scope.clone(),
            task_id: Some("task".into()),
            owner_state: "running".into(),
            report_revision: 1,
            receipt: None,
        });
        assert!(plans.can_repair(&scope, "plan", "ready"));
        assert!(
            plans.draft.is_empty()
                && plans.saved_plan.is_none()
                && plans.view.as_ref().unwrap().binding.is_none()
        );
        assert!(!plans.can_repair(&context(2), "plan", "ready"));
        assert!(!plans.can_repair(&scope, "other-plan", "ready"));
        assert!(!plans.can_repair(&scope, "plan", "other-node"));
        plans.view.as_mut().unwrap().pending = true;
        assert!(!plans.can_repair(&scope, "plan", "ready"));
        plans.view.as_mut().unwrap().pending = false;
        plans.view.as_mut().unwrap().repair_supported = false;
        assert!(!plans.can_repair(&scope, "plan", "ready"));
        plans.view.as_mut().unwrap().repair_supported = true;
        plans.view.as_mut().unwrap().review.as_mut().unwrap().repair_failures = Some(serde_json::from_value(serde_json::json!([{
            "node_id":"ready","operation_id":"operation","repair_digest":"a".repeat(64),"validation_attempt":1,"exit_code":7
        }])).unwrap());
        let first = serde_json::to_string(plans.review().unwrap()).unwrap();
        assert!(
            matches!(plans.repair_action(&scope, "plan", "ready", &first), Some(Action::ProposeRepair { plan_id, node_id }) if plan_id == "plan" && node_id == "ready")
        );
        let failure = &mut plans
            .view
            .as_mut()
            .unwrap()
            .review
            .as_mut()
            .unwrap()
            .repair_failures
            .as_mut()
            .unwrap()[0];
        failure.validation_attempt = 2;
        failure.repair_digest = "b".repeat(64);
        assert!(
            plans
                .repair_action(&scope, "plan", "ready", &first)
                .is_none(),
            "queued old click cannot prepare against refreshed evidence"
        );
        let current = serde_json::to_string(plans.review().unwrap()).unwrap();
        assert!(plans
            .repair_action(&scope, "plan", "ready", &current)
            .is_some());
        plans
            .view
            .as_mut()
            .unwrap()
            .review
            .as_mut()
            .unwrap()
            .repair_failures = Some(vec![]);
        assert!(plans
            .repair_action(&scope, "plan", "ready", &current)
            .is_none());
        plans.open = false;
        assert!(!plans.can_repair(&scope, "plan", "ready"));
    }
}
