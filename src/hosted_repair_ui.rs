//! Explicit hosted repair/recovery controls, fenced to the painted proof.
use crate::agent_task::{HostedRepairView, TaskId};
use iced::{
    widget::{button, checkbox, column, container, pick_list, scrollable, text},
    Element, Length,
};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub(crate) struct Reference {
    pub(crate) target: TaskId,
    proof: String,
    epoch: Arc<()>,
}
#[derive(Clone, Copy, Debug)]
pub(crate) enum Action {
    Source(TaskId),
    Preview,
    ApplyConsent(bool),
    Apply,
    ReviewResolution,
    ResolveConsent(bool),
    Resolve,
}
#[derive(Default)]
pub(crate) struct State {
    target: Option<TaskId>,
    proof: String,
    epoch: Arc<()>,
    pub(crate) source: Option<TaskId>,
    pub(crate) apply_consent: bool,
    pub(crate) resolve_consent: bool,
    pub(crate) error: Option<String>,
}
fn proof(view: &HostedRepairView, revision: Option<u64>) -> String {
    format!(
        "{:?}",
        (
            revision,
            view.can_review,
            view.review.as_ref().map(|r| &r.digest),
            &view.pending_operation,
            view.resolution.as_ref().map(|r| &r.digest),
            view.receipt.as_ref().map(|r| (
                &r.operation,
                &r.digest,
                r.applied,
                r.resolved_unapplied,
                &r.resolution_digest
            )),
            view.busy,
            &view.error
        )
    )
}
impl State {
    pub(crate) fn retire(&mut self) {
        self.epoch = Arc::new(());
        self.apply_consent = false;
        self.resolve_consent = false;
    }
    pub(crate) fn sync(
        &mut self,
        target: Option<TaskId>,
        revision: Option<u64>,
        view: Option<&HostedRepairView>,
    ) -> bool {
        let next = view.map(|v| proof(v, revision)).unwrap_or_default();
        let changed = self.target != target || self.proof != next;
        if changed {
            if self.target != target {
                self.source = None;
            }
            self.target = target;
            self.proof = next;
            self.retire();
            self.error = None;
        }
        if self.source.is_some_and(|source| {
            view.is_none_or(|v| !v.candidates.iter().any(|(id, _)| *id == source))
        }) {
            self.source = None;
            self.retire();
            return true;
        }
        changed
    }
    pub(crate) fn target(&self) -> Option<TaskId> {
        self.target
    }
    pub(crate) fn deactivate(&mut self) {
        self.target = None;
        self.proof.clear();
        self.source = None;
        self.error = None;
        self.retire();
    }
    pub(crate) fn reference(
        &self,
        target: TaskId,
        revision: Option<u64>,
        view: &HostedRepairView,
    ) -> Reference {
        Reference {
            target,
            proof: proof(view, revision),
            epoch: self.epoch.clone(),
        }
    }
    pub(crate) fn accepts(
        &self,
        reference: &Reference,
        revision: Option<u64>,
        view: &HostedRepairView,
    ) -> bool {
        Arc::ptr_eq(&reference.epoch, &self.epoch) && reference.proof == proof(view, revision)
    }
    pub(crate) fn current(
        &self,
        target: TaskId,
        revision: Option<u64>,
        view: &HostedRepairView,
    ) -> bool {
        self.target == Some(target) && self.proof == proof(view, revision)
    }
    pub(crate) fn choose(&mut self, source: TaskId) {
        self.source = Some(source);
        self.error = None;
        self.retire();
    }
    pub(crate) fn begin(&mut self) {
        self.error = None;
        self.retire();
    }
    pub(crate) fn failed(&mut self, error: String) {
        self.retire();
        self.error = Some(error);
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Choice {
    id: TaskId,
    label: String,
}
impl std::fmt::Display for Choice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} · {}", self.label, self.id)
    }
}

pub(crate) fn view(
    state: &State,
    target: TaskId,
    revision: Option<u64>,
    view: HostedRepairView,
    font: f32,
    source_matches: bool,
) -> Element<'static, crate::Message> {
    use crate::Message;
    let reference = state.reference(target, revision, &view);
    let current = state.current(target, revision, &view);
    let error = state.error.as_deref().or(view.error.as_deref());
    let enabled = !view.busy && error.is_none();
    let mut card = column![text("Workspace repair").size(font)].spacing(6);
    if let Some(operation) = &view.pending_operation {
        card = card.push(text(format!("Protected repair operation: {operation}")).size(font));
        let mut inspect =
            button(text("Review interrupted repair").size(font)).style(button::secondary);
        if !view.busy {
            inspect = inspect.on_press(Message::TaskRepair(
                reference.clone(),
                Action::ReviewResolution,
            ));
        }
        card = card.push(inspect);
        if let Some(review) = &view.resolution {
            let outcome = match review.outcome {
                jterm_core::agent_workspace::NativeRepairResolutionOutcome::Applied => "Applied",
                jterm_core::agent_workspace::NativeRepairResolutionOutcome::NotApplied => {
                    "Not applied"
                }
            };
            let evidence = &review.receipt.evidence;
            let body=format!("Observed outcome: {outcome}\nObserved HEAD: {}\nOriginal HEAD: {}\nRepair HEAD: {}\nObserved fingerprint: {}\nOperation: {}",review.observed_head,evidence.target_head,evidence.repair_head,review.observed_fingerprint,review.receipt.operation);
            card = card
                .push(scrollable(text(body).font(iced::Font::MONOSPACE).size(font)).height(180.0));
            let token = reference.clone();
            let mut consent = checkbox(current && state.resolve_consent)
                .label("I reviewed this outcome")
                .text_size(font);
            if enabled {
                consent = consent.on_toggle(move |yes| {
                    Message::TaskRepair(token.clone(), Action::ResolveConsent(yes))
                });
            }
            let mut confirm = button(text("Confirm observed outcome").size(font));
            if enabled && current && state.resolve_consent {
                confirm = confirm.on_press(Message::TaskRepair(reference.clone(), Action::Resolve));
            }
            card = card.push(consent).push(confirm);
        }
    } else if view.can_review || view.review.is_some() {
        let choices: Vec<_> = view
            .candidates
            .iter()
            .filter(|(id, _)| *id != target)
            .map(|(id, label)| Choice {
                id: *id,
                label: crate::review_text::visible_bounded(label, 160),
            })
            .collect();
        let selected = choices
            .iter()
            .find(|choice| current && Some(choice.id) == state.source)
            .cloned();
        if view.busy {
            card = card.push(text("Waiting for the Workspace host…").size(font));
        } else {
            let token = reference.clone();
            card = card.push(
                pick_list(choices, selected, move |choice: Choice| {
                    Message::TaskRepair(token.clone(), Action::Source(choice.id))
                })
                .placeholder("Choose a repair task candidate")
                .text_size(font)
                .width(Length::Fill),
            );
        }
        let mut preview =
            button(text("Preview repair transfer").size(font)).style(button::secondary);
        if !view.busy && view.can_review && current && state.source.is_some() {
            preview = preview.on_press(Message::TaskRepair(reference.clone(), Action::Preview));
        }
        card = card.push(preview);
        if let Some(review) = view.review.as_ref().filter(|_| source_matches && current) {
            let e = &review.evidence;
            let body=format!("Original task: {}\nRepair task: {}\nOriginal HEAD: {}\nRepair HEAD: {}\nFailed verification: {}\nRepair verification: {}\n{}",e.target,e.source,e.target_head,e.repair_head,e.target_validation_run_id,e.source_validation_run_id,review.diff);
            card = card
                .push(scrollable(text(body).font(iced::Font::MONOSPACE).size(font)).height(220.0));
            let token = reference.clone();
            let mut consent = checkbox(state.apply_consent)
                .label("I reviewed these changes")
                .text_size(font);
            if enabled && view.can_review {
                consent = consent.on_toggle(move |yes| {
                    Message::TaskRepair(token.clone(), Action::ApplyConsent(yes))
                });
            }
            let mut apply = button(text("Apply reviewed repair").size(font));
            if enabled && view.can_review && state.apply_consent {
                apply = apply.on_press(Message::TaskRepair(reference.clone(), Action::Apply));
            }
            card = card.push(consent).push(apply);
        }
    }
    if let Some(receipt) = view.receipt {
        let outcome = if receipt.applied {
            "Applied; fresh validation is still required"
        } else if receipt.resolved_unapplied {
            "Not applied; original failed validation retained"
        } else {
            "Outcome unconfirmed"
        };
        card = card.push(
            text(format!(
                "Repair receipt · {outcome}\nOperation: {}\nReview digest: {}",
                receipt.operation, receipt.digest
            ))
            .size(font),
        );
    }
    if let Some(error) = error {
        card = card.push(
            text(crate::review_text::visible_bounded(error, 2048))
                .size(font)
                .style(text::danger),
        );
    }
    container(card)
        .padding(8)
        .width(Length::Fill)
        .style(container::bordered_box)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn facts() -> HostedRepairView {
        HostedRepairView {
            can_review: true,
            candidates: vec![(TaskId::new(), "Repair".into())],
            review: None,
            pending_operation: None,
            resolution: None,
            receipt: None,
            busy: false,
            error: None,
        }
    }
    #[test]
    fn source_selection_retires_a_painted_action() {
        let target = TaskId::new();
        let mut state = State::default();
        let view = facts();
        state.sync(Some(target), Some(4), Some(&view));
        let old = state.reference(target, Some(4), &view);
        state.choose(view.candidates[0].0);
        assert!(!state.accepts(&old, Some(4), &view));
        assert!(!state.apply_consent && !state.resolve_consent);
    }
    #[test]
    fn task_change_and_return_never_revives_consent() {
        let target = TaskId::new();
        let mut state = State::default();
        let view = facts();
        state.sync(Some(target), Some(4), Some(&view));
        let old = state.reference(target, Some(4), &view);
        state.apply_consent = true;
        state.sync(Some(TaskId::new()), Some(4), Some(&view));
        state.sync(Some(target), Some(4), Some(&view));
        assert!(!state.accepts(&old, Some(4), &view));
        assert!(!state.apply_consent);
        assert!(state.source.is_none());
    }
    #[test]
    fn revision_busy_and_error_changes_retire_both_approvals() {
        let target = TaskId::new();
        let mut state = State::default();
        let mut view = facts();
        state.sync(Some(target), Some(4), Some(&view));
        let old = state.reference(target, Some(4), &view);
        state.apply_consent = true;
        state.resolve_consent = true;
        assert!(!state.accepts(&old, Some(5), &view));
        view.busy = true;
        state.sync(Some(target), Some(4), Some(&view));
        assert!(!state.apply_consent && !state.resolve_consent);
        assert!(!state.accepts(&old, Some(4), &view));
        state.failed("Unknown result".into());
        assert!(state.error.is_some());
    }
    #[test]
    fn protected_recovery_does_not_require_transfer_or_diff_capability() {
        let target = TaskId::new();
        let mut state = State::default();
        let mut view = facts();
        view.can_review = false;
        view.candidates.clear();
        view.pending_operation = Some("pending".into());
        state.sync(Some(target), Some(4), Some(&view));
        let current = state.reference(target, Some(4), &view);
        assert!(state.accepts(&current, Some(4), &view));
        assert!(state.current(target, Some(4), &view));
        assert!(!state.resolve_consent);
    }
    #[test]
    fn hiding_and_reopening_the_same_inspector_retires_old_pointer_actions() {
        let target = TaskId::new();
        let mut state = State::default();
        let view = facts();
        state.sync(Some(target), Some(4), Some(&view));
        let old = state.reference(target, Some(4), &view);
        state.deactivate();
        state.sync(Some(target), Some(4), Some(&view));
        assert!(!state.accepts(&old, Some(4), &view));
    }
}
