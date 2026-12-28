//! Workflow picker overlay state: the iced mirror of anvil's palette workflow
//! tier (`Ctrl+Shift+M`, or the "Workflows" palette action) plus its
//! parameter dialog.
//!
//! The picker fuzzy-searches the loaded workflow list; accepting a workflow
//! without arguments renders and inserts it at its opening session’s prompt for review,
//! while one with arguments opens the per-argument form. Nothing ever
//! executes: the rendered command goes through the same `PromptRecall` review
//! boundary as history recall.
//!
//! Loading uses the shared bounded background refresh service. The opening
//! identity, query and target survive a refresh, while individual row choices
//! carry the library revision so delayed clicks cannot select a replacement.
//!
//! The shared [`jterm_core::workflows::WorkflowPicker`] ranks the fuzzy text.
//! This overlay filters its results and pages through library indices.
//! [`ArgsForm`] distinguishes untouched required parameters from explicitly
//! emptied inputs so the shared renderer can report missing values.

#[path = "workflow_picker/query.rs"]
mod query;

use crate::review_text::{bound_input_line, line_is_unsafe};
#[cfg(test)]
use crate::workflows;
use crate::workflows::{ArgsForm, Workflow};
use jterm_core::workflows::{
    PickerPolicy, RefreshSnapshot, WorkflowPicker, MAX_PICKER_QUERY_BYTES, MAX_WORKFLOWS,
};
use std::sync::{Arc, OnceLock};

/// One page of widgets. The shared picker's cached ranking covers the entire
/// bounded library, so navigation never needs a second search or a new query.
pub(crate) const MAX_RESULTS: usize = 15;
const PICKER_POLICY: PickerPolicy = PickerPolicy::new(MAX_WORKFLOWS, false);

fn bound_arg_value(value: impl Into<String>) -> String {
    bound_input_line(
        &value.into(),
        jterm_core::workflows::MAX_WORKFLOW_FIELD_BYTES,
    )
}

const MAX_WORKFLOW_FEEDBACK_BYTES: usize = 256;

pub(crate) fn bound_workflow_feedback(text: impl Into<String>) -> String {
    jterm_core::review_input::safe_inline_display(&text.into(), MAX_WORKFLOW_FEEDBACK_BYTES)
}

/// Only show declared names. Defaults and commands belong to the review flow.
pub(crate) fn argument_summary(workflow: &Workflow) -> String {
    let mut names = Vec::new();
    for arg in workflow.args.iter().take(4) {
        let kind = if arg.default.is_none() {
            "required"
        } else {
            "optional"
        };
        let name = jterm_core::review_input::safe_inline_display(&arg.name, 40);
        names.push(format!("{name} ({kind})"));
    }
    if workflow.args.len() > names.len() {
        names.push(format!("+{} more", workflow.args.len() - names.len()));
    }
    bound_workflow_feedback(names.join(" · "))
}

pub(crate) fn bound_workflow_arg_label(name: &str, description: &str, required: bool) -> String {
    let mut label = bound_workflow_feedback(name);
    if !description.is_empty() {
        label = format!("{label} — {}", bound_workflow_feedback(description));
    }
    if required {
        label = format!("{label} (required)");
    }
    bound_workflow_feedback(label)
}

/// 选择器状态。`entries` 保持 `workflows::load_all` 的目录优先级顺序（与
/// anvil 一致：更早的目录胜出同名项，目录内按文件名排序）；期间磁盘上的
/// 变更在下一次打开时生效。
static NEXT_PICKER_SNAPSHOT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A rendered row's immutable entry identity, independent of later filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkflowChoice {
    snapshot: u64,
    library_revision: u64,
    entry: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueryState {
    Text,
    Filtered,
    Invalid(&'static str),
    Rejected,
}

// WorkflowPicker owns its entries. With search_command disabled it only
// reads these three fields. Keep commands, paths and arguments in the
// original shared library even across edits and refresh polls.
fn search_picker(library: &[Workflow]) -> WorkflowPicker {
    let entries = library
        .iter()
        .map(|workflow| Workflow {
            name: workflow.name.clone(),
            description: workflow.description.clone(),
            tags: workflow.tags.clone(),
            command: String::new(),
            args: Vec::new(),
            shell: None,
            source_path: None,
        })
        .collect();
    WorkflowPicker::new(entries, PICKER_POLICY)
}

/// Copy buttons own only a revision, never an unredacted command. A new
/// query, selection, library or form edit retires even an unfinished click.
#[derive(Default)]
pub(crate) struct CommandCopy {
    revision: Arc<()>,
    pub(crate) copied: bool,
}

impl CommandCopy {
    pub(crate) fn revision(&self) -> Arc<()> {
        self.revision.clone()
    }
}

pub(crate) enum CopyAction {
    Review(usize, Workflow),
    Write(String),
    Error(String),
}

fn copyable_command(command: String) -> Result<String, String> {
    crate::review_text::validate_single_line(
        &command,
        jterm_core::workflows::MAX_WORKFLOW_COMMAND_BYTES,
    )
    .map_err(|error| error.to_string())?;
    Ok(command)
}

pub(crate) struct WorkflowPickerState {
    pub(crate) copy: CommandCopy,
    target_session_id: usize,
    widget_identity: Arc<()>,
    page_identity: Arc<()>,
    picker: WorkflowPicker,
    query: String,
    query_state: QueryState,
    pub(crate) filter_help: bool,
    // Indices into the immutable original library in core rank order.
    ranked: Vec<usize>,
    selected: usize,
    snapshot: u64,
    refresh_revision: u64,
    library_revision: u64,
    library: Arc<Vec<Workflow>>,
    loading: bool,
    load_error: Option<String>,
}

impl WorkflowPickerState {
    #[cfg(test)]
    pub(crate) fn new(target_session_id: usize, entries: Vec<Workflow>) -> Self {
        Self::from_library(target_session_id, Arc::new(entries))
    }

    fn from_library(target_session_id: usize, library: Arc<Vec<Workflow>>) -> Self {
        Self {
            copy: CommandCopy::default(),
            target_session_id,
            widget_identity: Arc::new(()),
            page_identity: Arc::new(()),
            ranked: (0..library.len().min(PICKER_POLICY.max_results())).collect(),
            selected: 0,
            picker: search_picker(&library),
            query: String::new(),
            query_state: QueryState::Text,
            filter_help: false,
            snapshot: NEXT_PICKER_SNAPSHOT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            refresh_revision: 0,
            library_revision: 0,
            library,
            loading: false,
            load_error: None,
        }
    }

    pub(crate) fn from_snapshot(
        target_session_id: usize,
        snapshot: RefreshSnapshot<Vec<Workflow>>,
    ) -> Self {
        let mut state = Self::from_library(target_session_id, snapshot.value);
        state.library_revision = snapshot.revision;
        state.refresh_revision = snapshot.revision;
        state.loading = snapshot.loading;
        state.load_error = snapshot.error;
        state
    }

    /// Publish new library contents once per revision without replacing the
    /// opening's native input state, query, or destination session.
    pub(crate) fn apply_snapshot(&mut self, snapshot: RefreshSnapshot<Vec<Workflow>>) -> bool {
        if snapshot.revision < self.refresh_revision {
            return false;
        }
        let changed = snapshot.revision != self.refresh_revision;
        self.refresh_revision = snapshot.revision;
        self.loading = snapshot.loading;
        self.load_error = snapshot.error;
        if snapshot.loading || !changed {
            return false;
        }
        if Arc::ptr_eq(&self.library, &snapshot.value) || self.library == snapshot.value {
            self.library = snapshot.value;
            return false;
        }
        let selected_path = self
            .selected_workflow()
            .and_then(|workflow| workflow.source_path.clone());
        self.library = snapshot.value;
        self.picker = search_picker(&self.library);
        self.refresh_page(selected_path.as_deref());
        self.library_revision = snapshot.revision;
        true
    }

    pub(crate) fn is_loading(&self) -> bool {
        self.loading
    }

    pub(crate) fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    /// Test seam (and any future caller with an explicit search path). 顺序由
    /// `workflows::load_library_from` 钉死为目录优先级顺序——`filtered()` 的
    /// 空查询分支直接暴露它。
    #[cfg(test)]
    pub(crate) fn load_from(target_session_id: usize, dirs: &[std::path::PathBuf]) -> Self {
        Self::new(target_session_id, workflows::load_library_from(dirs))
    }

    pub(crate) fn target_session_id(&self) -> usize {
        self.target_session_id
    }

    /// Retained widget state belongs to this opening, not a filtered row position.
    pub(crate) fn widget_identity(&self) -> Arc<()> {
        self.widget_identity.clone()
    }

    pub(crate) fn set_query_from_snapshot(&mut self, snapshot: u64, query: String) -> bool {
        if snapshot != self.snapshot {
            return false;
        }
        self.set_query(query);
        true
    }

    pub(crate) fn snapshot_identity(&self) -> u64 {
        self.snapshot
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.picker.is_empty()
    }

    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    pub(crate) fn query_error(&self) -> Option<&'static str> {
        match self.query_state {
            QueryState::Text | QueryState::Filtered => None,
            QueryState::Invalid(error) => Some(error),
            QueryState::Rejected => {
                Some("Query too long or contains unsupported characters. Edit the query to resume.")
            }
        }
    }

    pub(crate) fn selected(&self) -> usize {
        self.selected
    }

    pub(crate) fn match_count(&self) -> usize {
        self.ranked.len()
    }

    pub(crate) fn page_range(&self) -> std::ops::Range<usize> {
        let start = self.selected() / MAX_RESULTS * MAX_RESULTS;
        start..(start + MAX_RESULTS).min(self.match_count())
    }

    pub(crate) fn page_selection(&self) -> usize {
        self.selected() % MAX_RESULTS
    }

    /// A held click cannot follow a reused row or toolbar slot to another
    /// page. The query editor keeps its separate opening identity.
    pub(crate) fn page_identity(&self) -> Arc<()> {
        self.page_identity.clone()
    }

    pub(crate) fn accepts_page(&self, identity: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.page_identity, identity)
    }

    fn clear_page(&mut self) {
        self.copy = CommandCopy::default();
        self.page_identity = Arc::new(());
        self.ranked.clear();
        self.selected = 0;
    }

    /// Walk the core ranking only on edits or library changes, before paging.
    /// Its rows have the same offsets as the original templates. A name or
    /// source path need not uniquely identify a borrowed entry.
    fn refresh_page(&mut self, selected_path: Option<&std::path::Path>) {
        self.clear_page();
        if self.query_state == QueryState::Rejected {
            return;
        }
        let query = match query::Query::parse(&self.query) {
            Ok(query) => query,
            Err(error) => {
                self.query_state = QueryState::Invalid(error);
                return;
            }
        };
        self.query_state = if query.has_filters() {
            QueryState::Filtered
        } else {
            QueryState::Text
        };
        self.picker.set_query(query.text);
        let entries = self.picker.entries();
        let mut scan = query::Scan::default();
        for rank in 0..entries.len() {
            let Some(row) = self.picker.workflow_at_filtered(rank) else {
                break;
            };
            let entry = entries
                .element_offset(row)
                .expect("ranked row belongs to picker");
            let workflow = &self.library[entry];
            match query.matches(workflow, &mut scan) {
                Ok(true) => self.ranked.push(entry),
                Ok(false) => {}
                Err(error) => {
                    // A partial list could activate the wrong template.
                    self.ranked.clear();
                    self.query_state = QueryState::Invalid(error);
                    return;
                }
            }
        }
        if let Some(path) = selected_path {
            self.selected = self
                .ranked
                .iter()
                .position(|&index| self.library[index].source_path.as_deref() == Some(path))
                .unwrap_or(0);
        }
    }

    /// Keep the previous text editable, but never select its results after
    /// a rejected replacement or a silently truncated exclusion.
    fn reject_input(&mut self) {
        self.query_state = QueryState::Rejected;
        self.clear_page();
    }

    pub(crate) fn set_query(&mut self, query: impl Into<String>) {
        let mut query = query.into();
        if query.len() > MAX_PICKER_QUERY_BYTES {
            return self.reject_input();
        }
        query::normalize_spaces(&mut query);
        if line_is_unsafe(&query) {
            return self.reject_input();
        }
        if self.query_state != QueryState::Rejected && query == self.query {
            return self.select_first();
        }
        self.query = query;
        self.query_state = QueryState::Text;
        self.refresh_page(None);
    }

    pub(crate) fn push_query_text(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        if text.len() > MAX_PICKER_QUERY_BYTES - self.query.len() {
            self.reject_input();
            return false;
        }
        let mut next = self.query.clone();
        next.push_str(text);
        self.set_query(next);
        self.query_state != QueryState::Rejected
    }

    pub(crate) fn backspace(&mut self) -> bool {
        if self.query.pop().is_none() && self.query_state != QueryState::Rejected {
            return false;
        }
        self.query_state = QueryState::Text;
        self.refresh_page(None);
        true
    }

    /// 当前页过滤结果（最多 [`MAX_RESULTS`] 条）。空查询保持加载顺序；否则按
    /// 模糊匹配分数降序，同分保持加载顺序（稳定排序）。名称、描述与标签一起
    /// 参与匹配，对应 anvil 面板对 tags 的检索。
    pub(crate) fn filtered(&self) -> Vec<&Workflow> {
        self.ranked[self.page_range()]
            .iter()
            .map(|&entry| &self.library[entry])
            .collect()
    }

    fn select(&mut self, rank: usize) {
        if rank >= self.match_count() {
            return;
        }
        if !self.page_range().contains(&rank) {
            self.page_identity = Arc::new(());
        }
        if self.selected != rank {
            self.copy = CommandCopy::default();
        }
        self.selected = rank;
    }

    pub(crate) fn select_next(&mut self) {
        self.select((self.selected + 1) % self.match_count().max(1));
    }

    pub(crate) fn select_prev(&mut self) {
        self.select(
            self.selected
                .checked_sub(1)
                .unwrap_or_else(|| self.match_count().saturating_sub(1)),
        );
    }

    pub(crate) fn select_page(&mut self, forward: bool) {
        let target = if forward {
            (self.selected() + MAX_RESULTS).min(self.match_count().saturating_sub(1))
        } else {
            self.selected().saturating_sub(MAX_RESULTS)
        };
        self.select(target);
    }

    pub(crate) fn select_first(&mut self) {
        self.select(0);
    }

    pub(crate) fn select_last(&mut self) {
        self.select(self.match_count().saturating_sub(1));
    }

    /// 当前高亮的 workflow（按过滤结果中的位置）。
    pub(crate) fn selected_workflow(&self) -> Option<&Workflow> {
        self.ranked
            .get(self.selected)
            .map(|&entry| &self.library[entry])
    }

    /// Resolve a borrowed row in constant time without cloning its template.
    pub(crate) fn choice_for(&self, workflow: &Workflow) -> Option<WorkflowChoice> {
        if self.query_error().is_some() {
            return None;
        }
        let entry = self.library.element_offset(workflow)?;
        Some(WorkflowChoice {
            snapshot: self.snapshot,
            library_revision: self.library_revision,
            entry,
        })
    }

    /// A queued click can survive ordinary fuzzy edits. Explicit constraints
    /// apply to clicks too, including one queued before a filter was entered.
    pub(crate) fn resolve_choice(&self, choice: WorkflowChoice) -> Option<&Workflow> {
        if choice.snapshot != self.snapshot
            || choice.library_revision != self.library_revision
            || self.query_error().is_some()
            || (self.query_state == QueryState::Filtered && !self.ranked.contains(&choice.entry))
        {
            return None;
        }
        self.library.get(choice.entry)
    }
}

/// Opaque opening identity; Debug contains no workflow or argument content.
#[derive(Clone, Debug, Default)]
pub(crate) struct WorkflowArgsIdentity(Arc<()>);

impl WorkflowArgsIdentity {
    pub(crate) fn widget_identity(&self) -> Arc<()> {
        self.0.clone()
    }
}

/// One deferred submission, distinct even when the same form is retried.
#[derive(Clone, Debug)]
pub(crate) struct WorkflowArgsAttempt {
    opening: WorkflowArgsIdentity,
    identity: Arc<()>,
}

/// 参数填写表单状态，对应 anvil 的 workflow 对话框：每个声明的参数一行输入，
/// 以声明的默认值预填。值的记账交给 [`ArgsForm`]——它在类型里保留了"未填写
/// 且文件未声明默认值"与"用户显式清空"的区别，而这正是四份拷贝共有的缺陷所
/// 在：过去每个 UI（含此处）都用 `""` 预填每一个声明的参数，于是
/// `workflows::render` 里那条实现过、也单测过的 missing-values 守卫在全家族
/// 的四个终端里都触发不了，`kill -9 {pid}` 会以 `kill -9 ` 送到提示符。
///
/// 现在的契约：空值只有在文件这么说时才成立（`default = ""` 就是这么说）。
/// 声明了默认值的参数被清空仍然是一次显式的空值；没有声明默认值的参数留空则
/// 是"未填写"，渲染时报 `missing values:`，[`Self::missing`] 让视图在按下
/// Insert 之前就把这些行标出来。
pub(crate) struct WorkflowArgsState {
    pub(crate) copy: CommandCopy,
    target_session_id: usize,
    identity: WorkflowArgsIdentity,
    pending: Option<Arc<()>>,
    form: ArgsForm,
    /// Only the bounded display text is cached. Submission always uses the
    /// real form values and a fresh validation through ArgsForm::render.
    preview: OnceLock<Result<String, String>>,
    /// 最近一次渲染错误，内联显示在表单上（correction 卡片的 feedback 惯例）。
    pub feedback: Option<String>,
}

impl WorkflowArgsState {
    pub(crate) fn new(target_session_id: usize, workflow: Workflow) -> Self {
        Self {
            copy: CommandCopy::default(),
            target_session_id,
            identity: WorkflowArgsIdentity::default(),
            pending: None,
            form: ArgsForm::new(workflow),
            preview: OnceLock::new(),
            feedback: None,
        }
    }

    pub(crate) fn target_session_id(&self) -> usize {
        self.target_session_id
    }

    /// Each opening owns its immutable parameter shape. Edits and resets keep
    /// this identity, while even an identical reopened workflow gets a new one.
    pub(crate) fn identity(&self) -> WorkflowArgsIdentity {
        self.identity.clone()
    }

    pub(crate) fn accepts(&self, identity: &WorkflowArgsIdentity) -> bool {
        Arc::ptr_eq(&self.identity.0, &identity.0)
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn begin_delivery(&mut self) -> Option<WorkflowArgsAttempt> {
        if self.is_pending() {
            return None;
        }
        let identity = Arc::new(());
        self.copy = CommandCopy::default();
        self.pending = Some(identity.clone());
        self.feedback = None;
        Some(WorkflowArgsAttempt {
            opening: self.identity(),
            identity,
        })
    }

    pub(crate) fn accepts_delivery(&self, attempt: &WorkflowArgsAttempt) -> bool {
        self.accepts(&attempt.opening)
            && self
                .pending
                .as_ref()
                .is_some_and(|identity| Arc::ptr_eq(identity, &attempt.identity))
    }

    /// Only definite refusal before this payload's admission is retryable.
    pub(crate) fn reject_delivery(
        &mut self,
        attempt: &WorkflowArgsAttempt,
        reason: String,
    ) -> bool {
        if !self.accepts_delivery(attempt) {
            return false;
        }
        self.pending = None;
        self.set_feedback(reason);
        true
    }

    /// 表单正在填写的 workflow（视图取名称、描述与命令模板）。
    pub(crate) fn workflow(&self) -> &Workflow {
        self.form.workflow()
    }

    /// 第 `index` 行输入框当前应显示的文本。未填写且未声明默认值的行是空串——
    /// 它显示成什么，就是它的含义。
    pub(crate) fn value(&self, index: usize) -> &str {
        self.form.value(index)
    }

    /// Still-outstanding argument names, computed by the shared form. The view
    /// snapshots this once before drawing its at-most-64 rows, so its required
    /// labels cannot drift from the renderer's rule.
    pub(crate) fn missing(&self) -> Vec<&str> {
        self.form.missing()
    }

    /// Show missing arguments by name, including a required field that
    /// was cleared or contains only spaces. These display bindings never
    /// enter the form or the review/insert path. Use the shared parser for
    /// escapes, nested braces and the expansion limit even before completion.
    pub(crate) fn live_command_preview(&self) -> Result<&str, &str> {
        self.preview
            .get_or_init(|| {
                let mut values = self.form.values();
                for name in self.form.missing() {
                    values.insert(name.to_owned(), format!("{{{name}}}"));
                }
                crate::workflows::render(self.workflow(), &values)
                    .and_then(insertable_rendered_command)
                    .map(|command| crate::review_text::visible_bounded(&command, 4 * 1024))
                    .map_err(bound_workflow_feedback)
            })
            .as_deref()
            .map_err(String::as_str)
    }

    pub(crate) fn set_value(&mut self, index: usize, value: String) {
        self.copy = CommandCopy::default();
        self.pending = None;
        let value = bound_arg_value(value);
        if line_is_unsafe(&value) {
            self.set_feedback(
                "argument contains control or visual-spoofing characters and was not saved",
            );
            return;
        }
        self.form.set(index, value);
        self.preview.take();
        self.feedback = None;
    }

    pub(crate) fn set_feedback(&mut self, text: impl Into<String>) {
        self.feedback = Some(bound_workflow_feedback(text));
    }

    /// Return one row to the value declared by the workflow. For an argument
    /// without a default this restores the genuinely-unset state; assigning an
    /// empty string cannot express that distinction.
    pub(crate) fn reset_value(&mut self, index: usize) {
        self.copy = CommandCopy::default();
        self.pending = None;
        self.form.clear(index);
        self.preview.take();
        self.feedback = None;
    }

    /// 用当前值渲染模板。未填写的参数不会被当作空串提交，因此这里的
    /// `missing values:` 是真的缺值，逐字显示在表单的错误标签上。
    pub(crate) fn render(&self) -> Result<String, String> {
        let command = self.form.render()?;
        insertable_rendered_command(command)
    }
}

/// Rendered workflow text is typed at the prompt. Replacement characters and
/// visual spoofing must not leave the overlay as if they were the template.
pub(crate) fn insertable_rendered_command(command: String) -> Result<String, String> {
    if line_is_unsafe(&command) {
        return Err("rendered command contains control or visual-spoofing characters".to_string());
    }
    Ok(command)
}

/// The workflows overlay is either the searchable list or one workflow's
/// argument form; Escape closes both. Both variants are boxed: the picker's
/// matcher and entry list are far larger than the form, and this enum sits in
/// the app state full-time.
pub(crate) enum WorkflowOverlay {
    Picker(Box<WorkflowPickerState>),
    Args(Box<WorkflowArgsState>),
}

impl WorkflowOverlay {
    pub(crate) fn copy_revision(&self) -> Arc<()> {
        match self {
            Self::Picker(state) => state.copy.revision(),
            Self::Args(form) => form.copy.revision(),
        }
    }

    /// A parameterized row always opens for review, even with defaults.
    /// Only the explicit action in the form may export those values.
    pub(crate) fn copy_command(&mut self, revision: &Arc<()>) -> Option<CopyAction> {
        if !Arc::ptr_eq(revision, &self.copy_revision()) {
            return None;
        }
        let (copy, rendered) = match self {
            Self::Picker(state) => {
                let workflow = state.selected_workflow()?;
                if !workflow.args.is_empty() {
                    return Some(CopyAction::Review(
                        state.target_session_id(),
                        workflow.clone(),
                    ));
                }
                let result = crate::workflows::render(workflow, &Default::default());
                (&mut state.copy, result)
            }
            Self::Args(form) if form.is_pending() => return None,
            Self::Args(form) => {
                let result = form.render();
                (&mut form.copy, result)
            }
        };
        // The command may be much longer than the truncated display preview.
        let result = rendered.and_then(copyable_command);
        copy.copied = result.is_ok();
        Some(match result {
            Ok(command) => CopyAction::Write(command),
            Err(error) => CopyAction::Error(bound_workflow_feedback(error)),
        })
    }

    /// A retained picker backdrop cannot dismiss a later picker or Args form.
    pub(crate) fn accepts_picker_close(&self, snapshot: u64) -> bool {
        matches!(self, Self::Picker(state) if state.snapshot_identity() == snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::WorkflowArg;
    use std::path::PathBuf;

    fn library_snapshot(
        value: Arc<Vec<Workflow>>,
        revision: u64,
        loading: bool,
        error: Option<&str>,
    ) -> RefreshSnapshot<Vec<Workflow>> {
        RefreshSnapshot {
            value,
            revision,
            loading,
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn refreshed_library_keeps_opening_query_and_target_but_retires_old_rows() {
        let cached = Arc::new(vec![workflow("old deploy", "", &[])]);
        let mut state =
            WorkflowPickerState::from_snapshot(41, library_snapshot(cached.clone(), 1, true, None));
        let opening = state.snapshot_identity();
        let widget = state.widget_identity();
        let old_choice = state.choice_for(state.filtered()[0]).unwrap();
        state.set_query("deploy");
        assert!(state.is_loading());
        // Admission increments a revision but retains the old value. Polling
        // must not copy/rebuild that value or interrupt editing.
        assert!(!state.apply_snapshot(library_snapshot(cached, 2, true, None)));
        assert!(state.resolve_choice(old_choice).is_some());
        let loaded = Arc::new(vec![workflow("new deploy", "", &[])]);
        assert!(state.apply_snapshot(library_snapshot(loaded.clone(), 3, false, None)));
        assert!(!state.is_loading());
        assert_eq!(state.snapshot_identity(), opening);
        assert!(Arc::ptr_eq(&state.widget_identity(), &widget));
        assert_eq!(state.target_session_id(), 41);
        assert_eq!(state.query(), "deploy");
        assert_eq!(state.selected_workflow().unwrap().name, "new deploy");
        assert!(state.resolve_choice(old_choice).is_none());
        let new_choice = state.choice_for(state.filtered()[0]).unwrap();
        assert!(state.resolve_choice(new_choice).is_some());
        assert!(!state.apply_snapshot(library_snapshot(loaded, 3, false, None)));
    }

    #[test]
    fn failed_refresh_keeps_cached_rows_query_and_selection() {
        let cached = Arc::new(vec![workflow("one", "", &[]), workflow("two", "", &[])]);
        let mut state =
            WorkflowPickerState::from_snapshot(9, library_snapshot(cached.clone(), 1, true, None));
        state.select_next();
        assert_eq!(state.selected(), 1);
        assert!(!state.apply_snapshot(library_snapshot(cached, 2, false, Some("Refresh failed"),)));
        assert!(!state.is_loading());
        assert_eq!(state.load_error(), Some("Refresh failed"));
        assert_eq!(state.selected(), 1);
        assert_eq!(state.selected_workflow().unwrap().name, "two");
        assert_eq!(state.target_session_id(), 9);
    }

    #[test]
    fn identical_reload_keeps_selection_and_changed_reload_follows_source_path() {
        let mut first = workflow("first", "", &[]);
        first.source_path = Some("/workflows/first.yaml".into());
        let mut second = workflow("second", "", &[]);
        second.source_path = Some("/workflows/second.yaml".into());
        let cached = Arc::new(vec![first.clone(), second.clone()]);
        let mut state =
            WorkflowPickerState::from_snapshot(7, library_snapshot(cached.clone(), 1, true, None));
        state.select_next();
        let choice = state.choice_for(state.filtered()[1]).unwrap();
        // A successful re-read has a fresh Arc even when no file changed.
        assert!(!state.apply_snapshot(library_snapshot(
            Arc::new(cached.as_ref().clone()),
            2,
            false,
            None,
        )));
        assert_eq!(state.selected(), 1);
        assert!(state.resolve_choice(choice).is_some());
        second.command = "echo changed".into();
        let mut added = workflow("added", "", &[]);
        added.source_path = Some("/workflows/added.yaml".into());
        assert!(state.apply_snapshot(library_snapshot(
            Arc::new(vec![added, first.clone(), second]),
            3,
            false,
            None,
        )));
        assert_eq!(state.selected(), 2);
        assert_eq!(state.selected_workflow().unwrap().name, "second");
        assert!(state.resolve_choice(choice).is_none());
        assert!(state.apply_snapshot(library_snapshot(Arc::new(vec![first]), 4, false, None,)));
        assert_eq!(state.selected(), 0);
        assert_eq!(state.selected_workflow().unwrap().name, "first");
    }

    fn argument_form(name: &str) -> WorkflowArgsState {
        let mut definition = workflow(name, "", &[]);
        definition.command = "echo {value}".into();
        definition.args = vec![WorkflowArg {
            name: "value".into(),
            description: String::new(),
            default: Some("default".into()),
        }];
        WorkflowArgsState::new(0, definition)
    }

    #[test]
    fn copy_uses_only_the_current_picker_selection_and_rechecks_rendering() {
        let mut row = workflow("one", "", &[]);
        row.command = "  echo 中文  ".into();
        let mut overlay = WorkflowOverlay::Picker(Box::new(WorkflowPickerState::new(
            7,
            vec![row.clone(), workflow("two", "", &[])],
        )));
        let click = overlay.copy_revision();
        assert!(
            matches!(overlay.copy_command(&click), Some(CopyAction::Write(s)) if s == row.command)
        );
        let WorkflowOverlay::Picker(state) = &mut overlay else {
            unreachable!()
        };
        assert!(state.copy.copied);
        state.select_next();
        state.select_prev();
        assert!(!state.copy.copied);
        assert!(overlay.copy_command(&click).is_none());
        let click = overlay.copy_revision();
        let WorkflowOverlay::Picker(state) = &mut overlay else {
            unreachable!()
        };
        state.set_query("arg:");
        assert!(overlay.copy_command(&click).is_none());
        assert!(overlay.copy_command(&overlay.copy_revision()).is_none());
        let WorkflowOverlay::Picker(state) = &mut overlay else {
            unreachable!()
        };
        state.set_query("");
        let click = state.copy.revision();
        row.command = "unsafe\ncommand".into();
        state.apply_snapshot(library_snapshot(Arc::new(vec![row]), 2, false, None));
        assert!(overlay.copy_command(&click).is_none());
        assert!(matches!(
            overlay.copy_command(&overlay.copy_revision()),
            Some(CopyAction::Error(_))
        ));
    }

    #[test]
    fn copy_reviews_defaults_and_never_uses_a_placeholder_or_clipped_preview() {
        let mut row = argument_form("build").workflow().clone();
        let mut picker =
            WorkflowOverlay::Picker(Box::new(WorkflowPickerState::new(7, vec![row.clone()])));
        let from_list = picker.copy_revision();
        assert!(
            matches!(picker.copy_command(&from_list), Some(CopyAction::Review(7,w)) if w == row)
        );
        row.args[0].default = None;
        let mut overlay = WorkflowOverlay::Args(Box::new(WorkflowArgsState::new(7, row)));
        assert!(overlay.copy_command(&from_list).is_none());
        let empty = overlay.copy_revision();
        assert!(matches!(
            overlay.copy_command(&empty),
            Some(CopyAction::Error(_))
        ));
        let WorkflowOverlay::Args(form) = &mut overlay else {
            unreachable!()
        };
        let long = "界".repeat(1365);
        form.set_value(0, long.clone());
        assert!(form.live_command_preview().unwrap().ends_with('…'));
        assert!(overlay.copy_command(&empty).is_none());
        let click = overlay.copy_revision();
        assert!(
            matches!(overlay.copy_command(&click), Some(CopyAction::Write(s)) if s == format!("echo {long}"))
        );
        let WorkflowOverlay::Args(form) = &mut overlay else {
            unreachable!()
        };
        assert!(form.copy.copied && !form.is_pending());
        form.reset_value(0);
        assert!(!form.copy.copied);
        form.set_value(0, "changed".into());
        assert!(overlay.copy_command(&click).is_none());
        let WorkflowOverlay::Args(form) = &mut overlay else {
            unreachable!()
        };
        let old = form.copy.revision();
        let attempt = form.begin_delivery().unwrap();
        assert!(overlay.copy_command(&old).is_none());
        assert!(overlay.copy_command(&overlay.copy_revision()).is_none());
        assert!(matches!(overlay,WorkflowOverlay::Args(form) if form.accepts_delivery(&attempt)));
    }

    #[test]
    fn command_copy_rejects_blank_unsafe_and_oversized_payloads() {
        for text in ["", "   ", "x\ny", "a\u{202e}", "a\u{fffd}"] {
            assert!(copyable_command(text.into()).is_err());
        }
        assert!(copyable_command("x".repeat(65537)).is_err());
        assert_eq!(copyable_command("x".repeat(65536)).unwrap().len(), 65536);
    }

    #[test]
    fn workflow_opening_target_does_not_follow_replacement_active_session() {
        let definition = argument_form("A").workflow().clone();
        let picker = WorkflowPickerState::new(41, vec![definition]);
        let mut form = WorkflowArgsState::new(
            picker.target_session_id(),
            picker.selected_workflow().unwrap().clone(),
        );
        form.set_value(0, "keep draft".into());
        let remaining_sessions = [73_usize];
        let replacement_active = remaining_sessions[0];
        assert_ne!(form.target_session_id(), replacement_active);
        assert!(!remaining_sessions.contains(&form.target_session_id()));
        let attempt = form.begin_delivery().unwrap();
        assert!(form.reject_delivery(
            &attempt,
            "the terminal session is no longer available".into()
        ));
        assert_eq!(form.value(0), "keep draft");
        assert_eq!(form.target_session_id(), 41);
    }

    #[test]
    fn workflow_query_and_background_removal_preserve_opening_target() {
        let definition = argument_form("A").workflow().clone();
        let mut picker = WorkflowPickerState::new(41, vec![definition]);
        picker.set_query("A");
        picker.select_next();
        let mut sessions = vec![41_usize, 73];
        sessions.retain(|&id| id != 73);
        assert_eq!(
            sessions
                .iter()
                .copied()
                .find(|&id| id == picker.target_session_id()),
            Some(41)
        );
        let form = WorkflowArgsState::new(
            picker.target_session_id(),
            picker.selected_workflow().unwrap().clone(),
        );
        assert_eq!(form.target_session_id(), 41);
        assert_eq!(picker.target_session_id(), 41);
    }

    #[test]
    fn args_delivery_rejection_preserves_draft_and_allows_a_new_attempt() {
        let mut form = argument_form("A");
        form.set_value(0, "reviewed value".into());
        let attempt = form.begin_delivery().unwrap();
        assert!(form.is_pending());
        assert!(form.begin_delivery().is_none());
        assert!(form.reject_delivery(&attempt, "prompt busy".into()));
        assert!(!form.is_pending());
        assert_eq!(form.value(0), "reviewed value");
        assert_eq!(form.feedback.as_deref(), Some("prompt busy"));
        let retry = form.begin_delivery().unwrap();
        assert!(!form.accepts_delivery(&attempt));
        assert!(form.accepts_delivery(&retry));
        assert!(!form.reject_delivery(&attempt, "stale failure".into()));
        assert!(form.accepts_delivery(&retry));
    }

    #[test]
    fn args_edit_or_reset_invalidates_deferred_delivery_before_new_text_is_used() {
        let mut form = argument_form("A");
        let old = form.begin_delivery().unwrap();
        form.set_value(0, "new text".into());
        assert!(!form.accepts_delivery(&old));
        assert!(!form.is_pending());
        let newer = form.begin_delivery().unwrap();
        form.reset_value(0);
        assert!(!form.accepts_delivery(&newer));
        assert_eq!(form.render().unwrap(), "echo default");
        assert!(form.begin_delivery().is_some());
    }

    #[test]
    fn args_delivery_from_closed_or_replaced_opening_cannot_affect_reopened_form() {
        let mut old = argument_form("A");
        let attempt = old.begin_delivery().unwrap();
        drop(old);
        let mut reopened = argument_form("A");
        let current = reopened.begin_delivery().unwrap();
        assert!(!reopened.accepts_delivery(&attempt));
        assert!(!reopened.reject_delivery(&attempt, "stale".into()));
        assert!(reopened.accepts_delivery(&current));
        assert_eq!(reopened.value(0), "default");
    }

    #[test]
    fn picker_query_callbacks_belong_to_their_opening_and_keep_typing_identity() {
        let old = WorkflowPickerState::new(0, vec![workflow("A", "", &[])]);
        let mut current = WorkflowPickerState::new(0, vec![workflow("A", "", &[])]);
        let identity = current.widget_identity();
        assert!(!current.set_query_from_snapshot(old.snapshot_identity(), "stale".into()));
        assert_eq!(current.query(), "");
        for query in ["A", "Al", ""] {
            assert!(current.set_query_from_snapshot(current.snapshot_identity(), query.into()));
            assert_eq!(current.query(), query);
            assert!(Arc::ptr_eq(&identity, &current.widget_identity()));
        }
        current.select_next();
        current.select_prev();
        assert!(Arc::ptr_eq(&identity, &current.widget_identity()));
        assert!(!Arc::ptr_eq(&identity, &old.widget_identity()));
    }

    #[test]
    fn picker_backdrop_close_only_accepts_its_current_opening() {
        let picker = WorkflowPickerState::new(0, vec![workflow("A", "", &[])]);
        let snapshot = picker.snapshot_identity();
        let current = WorkflowOverlay::Picker(Box::new(picker));
        assert!(current.accepts_picker_close(snapshot));
        let args = WorkflowOverlay::Args(Box::new(argument_form("A")));
        assert!(!args.accepts_picker_close(snapshot));
        let reopened = WorkflowOverlay::Picker(Box::new(WorkflowPickerState::new(
            0,
            vec![workflow("A", "", &[])],
        )));
        assert!(!reopened.accepts_picker_close(snapshot));
    }

    #[test]
    fn args_old_opening_cannot_edit_reset_submit_or_close_replacement() {
        let old = argument_form("A").identity();
        let mut current = Some(argument_form("B"));
        current.as_mut().unwrap().set_value(0, "B value".into());
        // The host uses this same admission check before each action.
        for action in 0..4 {
            let form = current.as_mut().unwrap();
            if form.accepts(&old) {
                match action {
                    0 => form.set_value(0, "stale".into()),
                    1 => form.reset_value(0),
                    2 => panic!("stale submit would recall {}", form.render().unwrap()),
                    _ => current = None,
                }
            }
            assert_eq!(current.as_ref().unwrap().value(0), "B value");
        }
    }

    #[test]
    fn args_same_opening_keeps_consecutive_edits_and_reset() {
        let mut form = argument_form("A");
        let identity = form.identity();
        for value in ["one", "two"] {
            assert!(form.accepts(&identity));
            form.set_value(0, value.into());
            assert_eq!(form.value(0), value);
        }
        form.reset_value(0);
        assert!(form.accepts(&identity));
        assert_eq!(form.render().unwrap(), "echo default");
    }

    #[test]
    fn args_identical_reopening_never_revives_old_callbacks_or_widget_state() {
        let old = argument_form("A").identity();
        let reopened = argument_form("A");
        assert!(!reopened.accepts(&old));
        assert!(!Arc::ptr_eq(
            &old.widget_identity(),
            &reopened.identity().widget_identity()
        ));
        assert!(reopened.accepts(&reopened.identity()));
    }

    fn workflow(name: &str, description: &str, tags: &[&str]) -> Workflow {
        Workflow {
            name: name.to_string(),
            description: description.to_string(),
            command: "echo ok".to_string(),
            tags: tags.iter().map(|tag| tag.to_string()).collect(),
            shell: None,
            args: Vec::new(),
            source_path: None,
        }
    }

    #[test]
    fn workflow_prefixes_intersect_exact_tags_and_declared_arguments() {
        let mut required = workflow("deploy", "", &["Git", "Code Review"]);
        required.args.push(WorkflowArg {
            name: "target".into(),
            description: String::new(),
            default: None,
        });
        let mut optional = required.clone();
        optional.name = "preview".into();
        optional.args[0].default = Some(String::new());
        optional.tags.push("local".into());
        let mut state = WorkflowPickerState::new(
            7,
            vec![
                required,
                optional,
                workflow("commit", "", &["git"]),
                workflow("git", "Code Review", &["github"]),
            ],
        );
        assert!(!state.filter_help);
        for (input, expected) in [
            ("tag:git", vec!["deploy", "preview", "commit"]),
            ("TAG:GIT has:args -has:required", vec!["preview"]),
            ("标签：Git　有：必填参数", vec!["deploy"]),
            ("有：参数 -有：必填", vec!["preview"]),
            ("tag:git -has:args", vec!["commit"]),
            (r#"tag:"Code Review" -tag:local"#, vec!["deploy"]),
            ("标签：“code review” 标签：git", vec!["deploy", "preview"]),
            ("-标签：「Code Review」", vec!["commit", "git"]),
            // "pre" also spans the p in "deploy" and "Re" in its tag.
            ("tag:『Code Review』 pre", vec!["preview", "deploy"]),
            ("-tag:git", vec!["git"]),
            ("tag:git arg:target", vec!["deploy", "preview"]),
            ("参数：target　-必填：target", vec!["preview"]),
            ("可选：target", vec!["preview"]),
            ("-arg:target", vec!["commit", "git"]),
            ("required:target -optional:target", vec!["deploy"]),
            ("-required:target", vec!["preview", "commit", "git"]),
            ("ARG:target -optional:target dep", vec!["deploy"]),
            ("arg:TARGET", vec![]),
            ("arg:tar", vec![]),
            ("tag:gi", vec![]),
        ] {
            state.set_query(input);
            assert_eq!(state.query_error(), None, "{input}");
            let names: Vec<_> = state
                .filtered()
                .into_iter()
                .map(|row| row.name.as_str())
                .collect();
            assert_eq!(names, expected, "{input}");
            assert_eq!(
                state.selected_workflow().map(|w| w.name.as_str()),
                expected.first().copied()
            );
        }
        assert!(state.push_query_text("t"));
        assert_eq!(state.match_count(), 3);
        assert!(state.backspace());
        assert_eq!(state.match_count(), 0);
    }

    #[test]
    fn workflow_fragments_are_literal_and_search_only_the_requested_fields() {
        let mut check = workflow("Check 服务", "Local build", &["rust"]);
        check.command = "cargo check --profile {{profile}} *.rs".into();
        check.args.push(WorkflowArg {
            name: "profile".into(),
            description: "hidden".into(),
            default: Some("sensitive".into()),
        });
        let mut build = workflow("Build 服务", "Check 服务", &["check"]);
        build.command = "cargo build".into();
        let mut state = WorkflowPickerState::new(0, vec![check, build]);
        for (input, names) in [
            ("name:CHECK", vec!["Check 服务"]),
            ("desc:check", vec!["Build 服务"]),
            ("cmd:BUILd", vec!["Build 服务"]),
            ("name:服务 -desc:LOCAL", vec!["Build 服务"]),
            (
                "名称：服务　描述：「Local build」　命令：*.rs",
                vec!["Check 服务"],
            ),
            (
                r#"cmd:"CARGO CHECK" -name:build optional:profile"#,
                vec!["Check 服务"],
            ),
            ("tag:rust cmd:{{profile}} cmd:--pro", vec!["Check 服务"]),
            ("-命令：『cargo build』 name:e", vec!["Check 服务"]),
            ("cmd:CA cmd:go", vec!["Check 服务", "Build 服务"]),
            ("cmd:.*", vec![]),
            ("cmd:sensitive", vec![]),
            ("desc:hidden", vec![]),
            ("cargo", vec![]),
        ] {
            state.set_query(input);
            assert_eq!(state.query_error(), None, "{input}");
            let rows: Vec<_> = state.filtered().iter().map(|wf| wf.name.as_str()).collect();
            assert_eq!(rows, names, "{input}");
        }
        assert!(state.picker.entries().iter().all(|w| w.command.is_empty()));
    }

    #[test]
    fn command_fragments_recheck_uncropped_templates_on_library_change() {
        let mut first = workflow("deploy", "", &[]);
        first.command = format!("{}服务", "a".repeat(64 * 1024 - "服务".len()));
        first.source_path = Some("first.toml".into());
        let mut second = workflow("deploy safely", "", &[]);
        second.command = "echo 服务".into();
        second.source_path = Some("second.toml".into());
        let mut state = WorkflowPickerState::new(0, vec![second.clone(), first.clone()]);
        state.set_query("deploy");
        let ranking = state.ranked.clone();
        state.set_query("cmd:服务 deploy");
        assert_eq!(state.ranked, ranking);
        assert_eq!(state.match_count(), 2);
        state.select(state.ranked.iter().position(|&id| id == 1).unwrap());
        let old = state
            .choice_for(state.selected_workflow().unwrap())
            .unwrap();
        first.command = "false".into();
        let next = Arc::new(vec![first, second.clone()]);
        assert!(state.apply_snapshot(library_snapshot(next, 1, false, None)));
        assert!(state.resolve_choice(old).is_none());
        assert_eq!(state.selected_workflow(), Some(&second));
        assert_eq!(state.match_count(), 1);
    }

    #[test]
    fn fragment_scan_budget_rejects_partial_rankings_and_recovers() {
        let mut template = workflow("build", "", &["rust"]);
        template.command = "x".repeat(jterm_core::workflows::MAX_WORKFLOW_COMMAND_BYTES);
        let mut state = WorkflowPickerState::new(0, vec![template; 16]);
        // 16 × 64 KiB × 256 distinct needles fits exactly. A duplicate is free.
        let terms = (0..256).map(|n| format!("-cmd:z{n} ")).collect::<String>();
        state.set_query(format!("{terms}-cmd:Z1"));
        assert_eq!(state.match_count(), 16);
        let old = state.choice_for(state.filtered()[0]).unwrap();
        state.set_query(format!("{terms}-cmd:extra"));
        assert!(state.query_error().is_some());
        assert!(state.resolve_choice(old).is_none());
        assert_eq!(state.match_count(), 0);
        assert!(state.selected_workflow().is_none());
        state.set_query(format!("{terms}-cmd:extra -tag:rust"));
        assert_eq!(state.query_error(), None);
        assert_eq!(state.match_count(), 0);
        state.set_query("cmd:x");
        assert_eq!(state.match_count(), 16);
    }

    #[test]
    fn named_parameters_preserve_quoted_spaces_and_keep_values_private() {
        let mut wf = workflow("deploy", "", &[]);
        for (name, default) in [("target dir", None), ("build profile", Some("private"))] {
            wf.args.push(WorkflowArg {
                name: name.into(),
                description: "private".into(),
                default: default.map(str::to_owned),
            });
        }
        let summary = argument_summary(&wf);
        assert!(summary.contains("build profile (optional)"));
        assert!(summary.contains("(required)"));
        assert!(!summary.contains("private"));
        let mut state = WorkflowPickerState::new(0, vec![wf]);
        state.set_query("必填：『target dir』　可选：“build profile” has:required");
        assert_eq!(state.match_count(), 1);
        assert!(state.query().contains("target dir"));
        let choice = state.choice_for(state.filtered()[0]).unwrap();
        for input in [
            "arg:private",
            "private",
            "参数：「target  dir」",
            "-可选：「build profile」",
        ] {
            state.set_query(input);
            assert_eq!(state.query_error(), None);
            assert_eq!(state.match_count(), 0);
        }
        assert!(state.resolve_choice(choice).is_none());
        state.set_query(r#"optional:"build profile" -required:other"#);
        assert_eq!(state.match_count(), 1);
    }

    #[test]
    fn plain_and_escaped_workflow_text_reaches_the_core_unchanged() {
        let mut state = WorkflowPickerState::new(
            0,
            vec![
                workflow("tag:git", "", &["local"]),
                workflow("other", "tag:git", &["git"]),
            ],
        );
        for (input, suffix) in [
            (r"\-arg:branch", "-arg:branch"),
            (r"\必填：名字", "必填：名字"),
            ("  tagger:git  ", "  tagger:git  "),
            ("deploy tag:git", "deploy tag:git"),
            (r"\logs", r"\logs"),
            (r"\tag:git", "tag:git"),
            (r"\cmd:git", "cmd:git"),
            (r"name:git \-desc:old", "-desc:old"),
            (r"\名称：服务", "名称：服务"),
            ("deploy cmd:git", "deploy cmd:git"),
            (r"\-has:args", "-has:args"),
            (r"tag:local \tag:git", "tag:git"),
            ("标签：git　foo  bar ", "foo  bar "),
        ] {
            state.set_query(input);
            assert_eq!(state.query_error(), None, "{input}");
            assert_eq!(state.picker.query(), suffix);
        }
        state.set_query(r"\tag:git");
        assert_eq!(state.match_count(), 2);
        state.set_query(r"tag:local \tag:git");
        assert_eq!(state.selected_workflow().unwrap().name, "tag:git");
    }

    #[test]
    fn ranked_metadata_pages_borrow_original_templates_and_follow_source_refresh() {
        let mut entries: Vec<_> = (0..MAX_WORKFLOWS)
            .map(|i| {
                let selected = i % 4 == 3;
                let mut wf = workflow(
                    if i % 5 == 0 { "deploy" } else { "job" },
                    "deployment",
                    &[if selected { "git" } else { "github" }],
                );
                wf.command = format!("echo {i}");
                wf.source_path = Some(format!("/lib/{i}.yaml").into());
                wf
            })
            .collect();
        let mut reference = WorkflowPicker::new(entries.clone(), PICKER_POLICY);
        reference.set_query("deploy");
        let expected: Vec<_> = reference
            .filtered()
            .into_iter()
            .filter(|wf| wf.tags[0] == "git")
            .collect();
        let original = Arc::new(entries.clone());
        let mut state = WorkflowPickerState::from_snapshot(
            41,
            library_snapshot(original.clone(), 1, true, None),
        );
        for ch in "tag:git deploy".chars() {
            assert!(state.push_query_text(&ch.to_string()));
        }
        assert_eq!(state.match_count(), MAX_WORKFLOWS / 4);
        for page in expected.chunks(MAX_RESULTS) {
            let rows = state.filtered();
            assert_eq!(rows, page);
            for row in rows {
                let index = original
                    .element_offset(row)
                    .expect("original library reference");
                assert!(state.picker.entries()[index].command.is_empty());
                let choice = state.choice_for(row).unwrap();
                assert_eq!(choice.entry, index);
                assert_eq!(state.resolve_choice(choice), Some(row));
            }
            state.select_page(true);
        }
        let current = state.selected_workflow().unwrap();
        let choice = state.choice_for(current).unwrap();
        let source = current.source_path.clone();
        entries[choice.entry].name = "deploy".into();
        entries[choice.entry].command = "echo refreshed".into();
        entries.swap(0, choice.entry);
        assert!(state.apply_snapshot(library_snapshot(Arc::new(entries), 2, false, None)));
        assert!(state.resolve_choice(choice).is_none());
        let selected = state.selected_workflow().unwrap();
        assert_eq!(selected.source_path, source);
        assert_eq!(selected.command, "echo refreshed");
        assert_eq!(state.selected(), 0);
    }

    #[test]
    fn workflow_errors_and_new_constraints_block_stale_activation_until_repaired() {
        let mut state = WorkflowPickerState::new(
            7,
            vec![
                workflow("build", "", &["git"]),
                workflow("test", "", &["local"]),
            ],
        );
        let first = state.choice_for(state.filtered()[0]).unwrap();
        state.set_query("-tag:git");
        assert!(state.resolve_choice(first).is_none());
        let second = state.choice_for(state.filtered()[0]).unwrap();
        for invalid in [
            "tag:",
            "-标签：",
            "tag:\"\"",
            "tag:「  」",
            "-tag:“broken",
            "tag:\"a\"b",
            "has:bad",
            "-has:",
            "tag:git -tag:GIT",
            "name:",
            r#"desc:"""#,
            "-命令：“unterminated",
            "cmd:deploy -cmd:DEPLOY",
            "name:deploy -name:ploy",
            "-描述：build desc:『local build』",
            "has:args -has:args",
            "-has:args has:required",
            "-arg:",
            "参数：『名字",
            "optional:「」",
            "arg:port -arg:port",
            "optional:port required:port",
            "-has:required required:port",
            "arg:port -optional:port -required:port",
            "arg:port -has:args",
        ] {
            state.set_query(invalid);
            assert_eq!(state.query(), invalid);
            assert!(state.query_error().is_some(), "{invalid}");
            assert!(state.resolve_choice(second).is_none());
            state.select_next();
            assert_eq!(state.page_range(), 0..0);
            assert!(state.selected_workflow().is_none());
        }
        state.set_query("tag:");
        assert!(state.push_query_text("git"));
        assert_eq!(state.selected_workflow().unwrap().name, "build");
        for rejected in [
            "-tag:\u{fffd}git",
            "tag:\"my　project\"",
            "arg:「target　dir」",
            "cmd:「cargo　check」",
            "tag:git foo　bar",
            "tag:g\nit",
        ] {
            state.set_query(rejected);
            assert_eq!(state.query(), "tag:git");
            assert!(state.query_error().is_some());
            assert!(state.filtered().is_empty());
            assert!(state.resolve_choice(first).is_none());
        }
        let next = Arc::new(vec![workflow("new", "", &["git"])]);
        assert!(state.apply_snapshot(library_snapshot(next, 1, false, None)));
        assert!(state.query_error().is_some());
        assert!(state.selected_workflow().is_none());
        state.set_query("tag:git");
        assert_eq!(state.selected_workflow().unwrap().name, "new");
        assert!(state.resolve_choice(first).is_none());
    }

    #[test]
    fn queued_choice_preserves_the_original_raw_workflow_across_query_changes() {
        let mut first = workflow("alpha", "original", &["one"]);
        first.command = "printf '%s' 'raw \"A\"'".into();
        first.args = vec![WorkflowArg {
            name: "value".into(),
            description: "original argument".into(),
            default: Some("A".into()),
        }];
        first.source_path = Some(PathBuf::from("/original/alpha.yaml"));
        let mut state =
            WorkflowPickerState::new(0, vec![first.clone(), workflow("beta", "other", &[])]);
        state.set_query("alpha");
        let choice = state.choice_for(state.filtered()[0]).unwrap();
        state.set_query("beta");
        assert_eq!(state.filtered()[0].name, "beta");
        let resolved = state.resolve_choice(choice).unwrap();
        assert_eq!(resolved.command, first.command);
        assert_eq!(resolved.source_path, first.source_path);
        assert_eq!(resolved.args[0].default, first.args[0].default);
        assert_eq!(resolved.name, "alpha");
    }

    #[test]
    fn queued_choice_cannot_retarget_a_reopened_picker_or_foreign_entry() {
        let entry = workflow("same name", "", &[]);
        let first = WorkflowPickerState::new(0, vec![entry.clone()]);
        let choice = first.choice_for(first.filtered()[0]).unwrap();
        let second = WorkflowPickerState::new(0, vec![entry.clone()]);
        assert!(second.resolve_choice(choice).is_none());
        assert!(first.choice_for(&entry).is_none());
        assert!(first
            .resolve_choice(WorkflowChoice {
                snapshot: choice.snapshot,
                library_revision: choice.library_revision,
                entry: usize::MAX
            })
            .is_none());
    }

    #[test]
    fn empty_query_keeps_load_order_and_only_caps_the_visible_page() {
        let entries = (0..MAX_RESULTS + 5)
            .map(|i| workflow(&format!("wf-{i:02}"), "", &[]))
            .collect();
        let mut state = WorkflowPickerState::new(0, entries);
        assert_eq!(state.match_count(), MAX_RESULTS + 5);
        let filtered = state.filtered();
        assert_eq!(filtered.len(), MAX_RESULTS);
        assert_eq!(filtered[0].name, "wf-00");
        assert_eq!(
            state.selected_workflow().map(|wf| wf.name.as_str()),
            Some("wf-00")
        );
        let page = state.page_identity();
        state.select_next();
        assert!(state.accepts_page(&page));
        state.select_page(true);
        assert!(!state.accepts_page(&page));
        assert_eq!(state.page_range(), MAX_RESULTS..MAX_RESULTS + 5);
        assert_eq!(state.filtered().len(), 5);
        assert_eq!(state.page_selection(), 1);
        let choice = state.choice_for(state.filtered()[1]).unwrap();
        assert_eq!(state.resolve_choice(choice), state.selected_workflow());
        assert_eq!(state.selected_workflow().unwrap().name, "wf-16");
        state.select_page(false);
        assert_eq!(state.selected(), 1);
        assert!(!state.accepts_page(&page));
        assert_eq!(state.resolve_choice(choice).unwrap().name, "wf-16");
    }

    #[test]
    fn navigation_keeps_global_selection_on_the_drawn_page() {
        for count in [
            0,
            1,
            MAX_RESULTS,
            MAX_RESULTS + 1,
            2 * MAX_RESULTS,
            MAX_WORKFLOWS,
        ] {
            let entries = (0..count)
                .map(|i| workflow(&format!("wf-{i}"), "", &[]))
                .collect();
            let mut state = WorkflowPickerState::new(0, entries);
            let check = |state: &WorkflowPickerState, rank: usize| {
                assert_eq!(state.selected(), rank);
                assert_eq!(state.match_count(), count);
                let rows = state.filtered();
                assert!(rows.len() <= MAX_RESULTS);
                assert_eq!(rows.len(), state.page_range().len());
                assert_eq!(
                    rows.get(state.page_selection()).copied(),
                    state.selected_workflow()
                );
                if count > 0 {
                    assert_eq!(
                        state.selected_workflow().unwrap().name,
                        format!("wf-{rank}")
                    );
                }
            };
            state.select_page(false);
            check(&state, 0);
            state.select_prev();
            check(&state, count.saturating_sub(1));
            state.select_next();
            check(&state, 0);
            for rank in 0..count {
                check(&state, rank);
                state.select_next();
            }
            state.select_last();
            state.select_page(true);
            check(&state, count.saturating_sub(1));
            state.select_first();
            check(&state, 0);
        }
    }

    #[test]
    fn fuzzy_pages_cover_the_core_ranking_and_query_changes_retire_buttons() {
        let mut entries: Vec<_> = (0..3 * MAX_RESULTS)
            .map(|i| workflow(&format!("job-{i:02}"), "build", &["deploy"]))
            .collect();
        entries.push(workflow("deploy", "", &[]));
        let mut hidden = workflow("other", "", &[]);
        hidden.command = "deploy".into();
        entries.push(hidden);
        let mut reference =
            WorkflowPicker::new(entries.clone(), PickerPolicy::new(MAX_WORKFLOWS, false));
        reference.set_query("deploy");
        let expected = reference.filtered();
        assert_eq!(expected.len(), 3 * MAX_RESULTS + 1);
        let mut state = WorkflowPickerState::new(0, entries);
        state.select_last();
        let old = state.page_identity();
        state.set_query("deploy");
        assert!(!state.accepts_page(&old));
        assert_eq!(state.selected(), 0);
        assert_eq!(state.match_count(), expected.len());
        for page in expected.chunks(MAX_RESULTS) {
            assert_eq!(state.filtered(), page);
            state.select_page(true);
        }
        let page = state.page_identity();
        assert!(!state.push_query_text("\u{202e}"));
        // Rejected input must also retire the old page's actions.
        assert!(!state.accepts_page(&page));
        assert!(state.selected_workflow().is_none());
        assert!(state.push_query_text("!"));
        assert!(!state.accepts_page(&page));
        assert_eq!(state.page_range(), 0..0);
        assert!(state.selected_workflow().is_none());
        let empty = state.page_identity();
        assert!(state.backspace());
        assert!(!state.accepts_page(&empty));
        assert_eq!(state.filtered(), &expected[..MAX_RESULTS]);
        assert_eq!(state.match_count(), expected.len());
    }

    #[test]
    fn refresh_follows_a_workflow_across_pages_and_invalidates_its_old_page() {
        let mut entries: Vec<_> = (0..MAX_RESULTS * 2)
            .map(|i| workflow(&format!("job-{i}"), "", &[]))
            .collect();
        let mut target = workflow("job-last", "", &[]);
        target.source_path = Some("/workflows/last.yaml".into());
        entries.push(target.clone());
        let cached = Arc::new(entries.clone());
        let mut state =
            WorkflowPickerState::from_snapshot(41, library_snapshot(cached.clone(), 1, true, None));
        state.set_query("job");
        state.select_last();
        assert_eq!(state.selected_workflow(), Some(&target));
        let page = state.page_identity();
        let choice = state.choice_for(state.filtered()[0]).unwrap();
        assert!(!state.apply_snapshot(library_snapshot(cached, 2, false, None)));
        assert!(state.accepts_page(&page));
        entries.rotate_right(3);
        entries[2].command = "echo updated".into();
        assert!(state.apply_snapshot(library_snapshot(Arc::new(entries), 3, false, None)));
        assert!(!state.accepts_page(&page));
        assert!(state.resolve_choice(choice).is_none());
        assert_eq!(state.query(), "job");
        assert_eq!(state.target_session_id(), 41);
        assert_eq!(state.selected(), 2);
        assert_eq!(state.selected_workflow().unwrap().command, "echo updated");
        assert!(!WorkflowPickerState::new(41, vec![]).accepts_page(&state.page_identity()));
    }

    #[test]
    fn fuzzy_query_matches_name_description_and_tags() {
        let mut state = WorkflowPickerState::new(
            0,
            vec![
                workflow("Deploy to staging", "", &[]),
                workflow("Ship it", "run the deploy playbook", &[]),
                workflow("Tunnel", "ssh forward", &["deploy", "net"]),
                workflow("Unrelated", "nothing", &[]),
            ],
        );
        state.set_query("deploy");
        let names: Vec<&str> = state.filtered().iter().map(|wf| wf.name.as_str()).collect();
        assert_eq!(
            names.len(),
            3,
            "tags and descriptions must match: {names:?}"
        );
        assert!(!names.contains(&"Unrelated"));
    }

    #[test]
    fn selection_wraps_and_click_index_resolves() {
        let mut state =
            WorkflowPickerState::new(0, vec![workflow("one", "", &[]), workflow("two", "", &[])]);
        state.select_prev();
        assert_eq!(state.selected(), 1);
        assert_eq!(
            state.filtered().get(1).map(|wf| wf.name.as_str()),
            Some("two")
        );
        state.select_next();
        assert_eq!(state.selected(), 0);
        assert!(state.filtered().get(2).is_none());
    }

    #[test]
    fn iced_query_input_crosses_the_shared_query_boundary() {
        let mut state = WorkflowPickerState::new(0, vec![workflow("alpha", "", &[])]);
        state.set_query(format!(
            "{}\nignored",
            "x".repeat(jterm_core::workflows::MAX_PICKER_QUERY_BYTES + 16)
        ));
        assert!(state.query().len() <= jterm_core::workflows::MAX_PICKER_QUERY_BYTES);
        assert!(!state.query().contains('\n'));
        assert!(state.query_error().is_some());
        let full = "x".repeat(MAX_PICKER_QUERY_BYTES);
        state.set_query(&full);
        assert!(state.query_error().is_none());
        assert_eq!(state.picker.query(), full);
        assert!(!state.push_query_text("界"));
        assert_eq!(state.query(), full);
        assert!(state.query_error().is_some());
        assert_eq!(state.selected(), 0);
        assert_eq!(state.picker.policy(), PICKER_POLICY);
        assert!(!state.picker.policy().search_command());
        state.set_query("alpha");
        state.set_query("deploy\u{202e}");
        assert_eq!(state.query(), "alpha");
        assert!(!state.query().contains('\u{202e}'));
        assert!(!state.query().contains('\u{fffd}'));
        // Retain the safe text, but never recall a previous selection after
        // rejecting an editor replacement. Re-entering that text recovers.
        assert!(state.query_error().is_some());
        assert!(state.filtered().is_empty());
        assert!(state.selected_workflow().is_none());
        state.set_query("alpha");
        assert!(state.query_error().is_none());
        assert_eq!(state.selected_workflow().unwrap().name, "alpha");
    }

    #[test]
    fn load_from_reads_the_given_search_path_only() {
        let dir = std::env::temp_dir().join(format!(
            "frost-workflow-picker-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.yaml"), "name: A\ncommand: echo a\n").unwrap();
        std::fs::write(dir.join("broken.yaml"), "name: [not\n").unwrap();

        let state = WorkflowPickerState::load_from(0, std::slice::from_ref(&dir));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(state.filtered().len(), 1);
        assert_eq!(state.selected_workflow().unwrap().name, "A");

        let missing = PathBuf::from("/nonexistent/frost/workflows/never");
        assert!(WorkflowPickerState::load_from(0, std::slice::from_ref(&missing)).is_empty());
    }

    #[test]
    fn args_form_prefills_defaults_and_withholds_the_undeclared_ones() {
        let workflow = Workflow {
            name: "Deploy".to_string(),
            description: String::new(),
            command: "deploy {service} --env={{env}}".to_string(),
            tags: Vec::new(),
            shell: None,
            args: vec![
                WorkflowArg {
                    name: "service".to_string(),
                    description: String::new(),
                    default: Some("api".to_string()),
                },
                WorkflowArg {
                    name: "env".to_string(),
                    description: String::new(),
                    default: None,
                },
            ],
            source_path: None,
        };
        let mut form = WorkflowArgsState::new(0, workflow);
        assert_eq!(form.value(0), "api");
        assert_eq!(form.value(1), "");

        // 声明了默认值的行不缺；没有声明默认值又没填的行缺，视图据此标注，
        // 渲染据此拒绝。这里曾经断言 `deploy api --env=` 渲染成功——那条断言
        // 是四个终端共有的缺陷留下的化石，不是要保住的行为。
        assert!(!form.missing().contains(&"service"));
        assert!(form.missing().contains(&"env"));
        let error = form.render().unwrap_err();
        assert!(error.contains("missing values: env"), "got {error}");

        form.set_value(1, "staging".to_string());
        assert!(!form.missing().contains(&"env"));
        assert_eq!(form.render().unwrap(), "deploy api --env=staging");
        form.set_value(1, "staging\u{202e}".to_string());
        assert_eq!(form.value(1), "staging");
        assert_eq!(form.render().unwrap(), "deploy api --env=staging");
        assert!(form
            .feedback
            .as_deref()
            .is_some_and(|text| text.contains("not saved")));
        form.set_value(1, "staging".to_string());

        // Reset is not the same operation as typing an empty string: the first
        // row returns to its declared default and the second returns to unset.
        form.set_value(0, "worker".to_string());
        form.reset_value(0);
        assert_eq!(form.value(0), "api");
        form.reset_value(1);
        assert!(form.missing().contains(&"env"));
        assert!(form.render().unwrap_err().contains("missing values: env"));
        form.set_value(1, "staging".to_string());

        // 清空一个声明了默认值的参数仍然是显式的空值：文件说过空值在这里有
        // 意义，它就不会回退到默认值，也不算缺值。
        form.set_value(0, String::new());
        assert!(!form.missing().contains(&"service"));
        assert_eq!(form.render().unwrap(), "deploy  --env=staging");

        // 只输入空白等于没输入：没有声明默认值的参数不接受空白冒充。
        form.set_value(1, "   ".to_string());
        assert!(form.missing().contains(&"env"));
        assert!(form.render().unwrap_err().contains("missing values: env"));

        // Overlay typing drops controls instead of storing a value that can
        // only fail later at render.
        form.set_value(1, "staging".to_string());
        form.set_value(0, "ok\nrm -rf /".to_string());
        assert_eq!(form.value(0), "okrm -rf /");

        form.set_value(
            1,
            format!(
                "{}!",
                "x".repeat(jterm_core::workflows::MAX_WORKFLOW_FIELD_BYTES)
            ),
        );
        assert_eq!(
            form.value(1).len(),
            jterm_core::workflows::MAX_WORKFLOW_FIELD_BYTES
        );
        assert!(!form.value(1).contains('!'));
        form.set_value(0, "api\u{202e}".to_string());
        assert!(!form.value(0).contains('\u{202e}'));
        assert!(!form.value(0).contains('\u{fffd}'));
        assert_eq!(form.value(0), "okrm -rf /");
        assert!(form
            .feedback
            .as_deref()
            .is_some_and(|text| text.contains("not saved")));
    }

    #[test]
    fn workflow_feedback_replaces_controls_and_stays_bounded() {
        let mut form = WorkflowArgsState::new(0, workflow("echo", "", &[]));
        form.set_feedback(format!(
            "Workflow could not be rendered: \u{1b}[31m\u{202e}{}",
            "x".repeat(400)
        ));
        let shown = form.feedback.expect("feedback");
        assert!(!shown.contains('\u{1b}'));
        assert!(!shown.contains('\u{202e}'));
        assert!(shown.contains('\u{fffd}'));
        assert!(shown.len() <= MAX_WORKFLOW_FEEDBACK_BYTES);
        assert!(shown.starts_with("Workflow could not be rendered"));
        let name = bound_workflow_feedback(format!("deploy \u{1b}[31m{}", "n".repeat(400)));
        assert!(!name.contains('\u{1b}'));
        assert!(name.len() <= MAX_WORKFLOW_FEEDBACK_BYTES);
        assert!(name.starts_with("deploy"));
        let arg = bound_workflow_arg_label("host\u{1b}[31m", "ssh target\u{202e}", true);
        assert!(!arg.contains('\u{1b}'));
        assert!(!arg.contains('\u{202e}'));
        assert!(arg.contains("(required)"));
        assert!(arg.len() <= MAX_WORKFLOW_FEEDBACK_BYTES);
        assert!(arg.starts_with("host"));
        let overflow = bound_workflow_arg_label(&format!("host{}", "n".repeat(400)), "desc", true);
        assert!(overflow.len() <= MAX_WORKFLOW_FEEDBACK_BYTES);
    }

    #[test]
    fn incomplete_preview_uses_the_same_brace_rules_as_submission() {
        let mut definition = argument_form("awk").workflow().clone();
        definition.command =
            r#"awk '{{print $1}' {{ value }} # {{"a":{{"b":1}}}} {{ env }}"#.into();
        definition.args.push(WorkflowArg {
            name: "env".into(),
            description: String::new(),
            default: None,
        });
        let mut form = WorkflowArgsState::new(0, definition);
        let incomplete = r#"awk '{{print $1}' default # {"a":{"b":1}} {env}"#;
        assert_eq!(form.live_command_preview(), Ok(incomplete));
        form.set_value(1, "   ".into());
        assert_eq!(form.live_command_preview(), Ok(incomplete));
        assert!(form.render().unwrap_err().contains("missing values: env"));
        form.set_value(1, "prod".into());
        assert_eq!(form.live_command_preview().unwrap(), form.render().unwrap());
        form.reset_value(1);
        assert_eq!(form.live_command_preview(), Ok(incomplete));
        assert_eq!(form.missing(), ["env"]);
    }

    #[test]
    fn workflow_preview_clips_only_the_display_and_reuses_it_until_edited() {
        let mut form = argument_form("unicode");
        let value = "界".repeat(1365);
        form.set_value(0, value.clone());
        let shown = form.live_command_preview().unwrap();
        assert!(std::ptr::eq(shown, form.live_command_preview().unwrap()));
        assert!(shown.len() <= 4 * 1024);
        let command = form.render().unwrap();
        assert_eq!(command, format!("echo {value}"));
        assert!(command.starts_with(shown.strip_suffix('…').unwrap()));
        form.set_value(0, "short".into());
        assert_eq!(form.live_command_preview(), Ok("echo short"));
    }

    #[test]
    fn preview_rejects_oversized_expansion_even_with_a_missing_argument_then_recovers() {
        let mut definition = argument_form("oversized").workflow().clone();
        definition.command = "{value}".repeat(17) + " {env}";
        definition.args.push(WorkflowArg {
            name: "env".into(),
            description: String::new(),
            default: None,
        });
        let mut form = WorkflowArgsState::new(0, definition);
        // A valid 4 KiB field repeated 17 times exceeds the shared 64 KiB limit.
        form.set_value(0, "x".repeat(4 * 1024));
        assert!(form.live_command_preview().is_err());
        assert!(form.render().is_err());
        form.reset_value(0);
        assert_eq!(
            form.live_command_preview().unwrap(),
            "default".repeat(17) + " {env}"
        );
        assert!(form.render().unwrap_err().contains("missing values: env"));
    }

    #[test]
    fn live_command_preview_handles_trimmed_double_braces_and_explicit_empty_defaults() {
        let mut wf = workflow("deploy", "", &[]);
        wf.command = "deploy {{ service }} --env {env} --tag {tag}".to_string();
        wf.args = vec![
            crate::workflows::WorkflowArg {
                name: "service".to_string(),
                description: String::new(),
                default: Some("api".to_string()),
            },
            crate::workflows::WorkflowArg {
                name: "env".to_string(),
                description: String::new(),
                default: None,
            },
            crate::workflows::WorkflowArg {
                name: "tag".to_string(),
                description: String::new(),
                default: Some(String::new()),
            },
        ];
        let mut form = WorkflowArgsState::new(0, wf);
        assert_eq!(
            form.live_command_preview().unwrap(),
            "deploy api --env {env} --tag "
        );
        form.set_value(1, "prod".to_string());
        assert_eq!(
            form.live_command_preview().unwrap(),
            "deploy api --env prod --tag "
        );
    }
}
