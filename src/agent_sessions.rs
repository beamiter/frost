//! Native session-library state. Discovery and resume validation live in core.
use crate::workspace_scope::{conversation_summary, project_choices, ConversationScope};
use jterm_core::agent_sessions::{
    validate_session_batch_tag, validate_session_details, AgentSession, SessionArchiveFilter,
    SessionBatchAction, SessionCatalog, SessionLaunch, SessionLibraryFilter,
    SessionLibrarySnapshot, SessionLibraryStore, SessionPreflight, SessionPreflightState,
    SessionProjectSummary, SessionProvider, SessionQuery, SessionScanner, SessionSearchIndex,
    SessionSort, SessionStatus, SESSION_ALIAS_MAX_BYTES, SESSION_BATCH_LIMIT,
    SESSION_QUERY_MAX_BYTES, SESSION_RESUME_ANYWAY_DELAY, SESSION_TAG_LIMIT, SESSION_TAG_MAX_BYTES,
};
use jterm_core::agent_task::{
    AgentRuntimeManager, AgentTask, DashboardActivity, TaskId, TaskManager,
};
use jterm_core::agent_workspace::{ConversationId, ConversationKind, WorkspaceRow};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub(crate) const PAGE_SIZE: usize = 80;
use std::time::{Duration, Instant};

/// Background rescans are measured from the end of the previous scan, so a
/// slow scan never starts back-to-back work or re-reads the library per tick.
const AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// Paste guards for the name/tag editor. A draft over the shared byte limits
/// stays visible with core's explanation (and Save disabled); only an
/// implausibly large paste is refused whole, keeping the previous draft.
const ALIAS_INPUT_LIMIT: usize = SESSION_ALIAS_MAX_BYTES * 4;
const TAGS_INPUT_LIMIT: usize = (SESSION_TAG_MAX_BYTES + 2) * SESSION_TAG_LIMIT * 4;
const BULK_TAG_INPUT_LIMIT: usize = SESSION_TAG_MAX_BYTES * 4;
/// A search between core's limit and this stays visible with core's
/// explanation; only an implausible paste is refused whole.
const QUERY_INPUT_LIMIT: usize = SESSION_QUERY_MAX_BYTES * 4;

/// The batch tag's problem, checked live with the rules `apply_batch`
/// enforces. An empty field only disables Add/Remove tag.
fn batch_tag_problem(tag: &str) -> Option<String> {
    if tag.trim().is_empty() {
        None
    } else {
        validate_session_batch_tag(tag).err()
    }
}

pub(crate) type SessionKey = (SessionProvider, String);
type OpenSessionKey = (SessionProvider, String, PathBuf);

// Display-only index. A destructive action rechecks the current catalog and source.
fn live_session_keys(catalog: &SessionCatalog) -> HashSet<(SessionProvider, &str)> {
    catalog
        .live_processes
        .iter()
        .map(|process| (process.provider, process.id.as_str()))
        .collect()
}

fn open_session_key(session: &AgentSession) -> OpenSessionKey {
    (
        session.provider,
        session.id.clone(),
        crate::workspace_sessions_bridge::source_profile(session),
    )
}

#[derive(Clone, Debug)]
pub(crate) struct WorkspaceSessionRef {
    epoch: u64,
    session: AgentSession,
}

fn same_launch_target(left: &AgentSession, right: &AgentSession) -> bool {
    left.provider == right.provider
        && left.id == right.id
        && left.source == right.source
        && left.cwd == right.cwd
        && left.archived == right.archived
}

#[derive(Clone, Debug)]
pub(crate) struct WorkspaceCliDeletion {
    id: jterm_core::agent_workspace::ConversationId,
    session: AgentSession,
}

pub(crate) fn session_key(session: &AgentSession) -> SessionKey {
    (session.provider, session.id.clone())
}

/// The latest scan observed another CLI holding this exact conversation.
/// Shown after the first resume request; a second explicit request for the
/// same identity, at least `SESSION_RESUME_ANYWAY_DELAY` later, proceeds.
/// Selection changes, Escape, a refresh that drops the identity or no longer
/// observes the process, and an attempt that ends without a spawn all retire
/// it, so the next Resume warns again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResumeWarning {
    pub(crate) key: SessionKey,
    pub(crate) text: String,
    /// When the warning was first shown; refreshing its text keeps this.
    pub(crate) shown_at: Instant,
}

/// The user's own organization change to the selected conversation that
/// may take it out of the current view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnChange {
    Archived,
    Restored,
    Unpinned,
    Organized,
    Batch,
}

impl OwnChange {
    /// Why the selected row left the view and which view finds it again.
    fn left_view(self) -> &'static str {
        match self {
            Self::Archived => {
                "You archived this conversation, so it left this view. Choose Archived here or All conversations to find or restore it."
            }
            Self::Restored => {
                "You restored this conversation to the library, so it left this view. Choose Active library or All conversations to find it."
            }
            Self::Unpinned => {
                "You unpinned this conversation, so it no longer matches this view. Turn off Pinned only or clear filters to find it."
            }
            Self::Organized => {
                "Its new name or tags no longer match this search or filter, so it left this view. Clear filters to find it."
            }
            Self::Batch => {
                "Your batch change moved this conversation out of this view. Clear filters or choose All conversations to find it."
            }
        }
    }
}

/// A frozen selection and the exact opening that rendered its actions.
#[derive(Clone, Debug)]
pub(crate) struct BatchRef {
    epoch: std::sync::Arc<()>,
    keys: std::sync::Arc<[SessionKey]>,
}

/// Every organization callback belongs to one explicit editor opening, even
/// when the same session is opened again after cancelling an earlier draft.
#[derive(Clone, Debug)]
pub(crate) struct OrganizationRef {
    key: SessionKey,
    epoch: std::sync::Arc<()>,
}

struct OrganizationEditor {
    reference: OrganizationRef,
    title: String,
    alias: String,
    tags: String,
    notice: Option<String>,
    /// Live result of core's `validate_session_details` for the draft; Save
    /// stays disabled while it explains a problem.
    invalid: Option<String>,
    saving: bool,
}

impl OrganizationEditor {
    fn revalidate(&mut self) {
        self.invalid = validate_session_details(&self.alias, &self.tags).err();
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum WorkspaceActivity {
    All,
    Running,
    Attention,
}

pub(crate) struct SessionLibrary {
    pub(crate) context: crate::workspace_context::ContextEditor,
    pub(crate) review: crate::workspace_review::WorkspaceReview,
    pub(crate) remote: crate::workspace_remote_ui::RemotePanel,
    pub(crate) missions: crate::workspace_mission::MissionPanel,
    pub(crate) context_inputs: crate::workspace_inspector::ContextInputs,
    pub(crate) context_input_focused: bool,
    pub(crate) menu_open: bool,
    pub(crate) menu_epoch: u64,
    pub(crate) tools: crate::workspace_tools::WorkspaceTools,
    pub(crate) delete_confirmation: Option<WorkspaceCliDeletion>,
    pub open: bool,
    pub(crate) workspace_pending: bool,
    pub(crate) workspace_task: Option<jterm_core::agent_task::TaskId>,
    pub(crate) task_read_positions: HashMap<jterm_core::agent_task::TaskId, f32>,
    pub(crate) workspace_scroll: crate::workspace_visibility::ScrollBookmark,
    pub(crate) workspace_revealed: bool,
    catalog_epoch: u64,
    pub(crate) workspace: crate::workspace_sessions_bridge::WorkspaceSessions,
    workspace_source: Option<OpenSessionKey>,
    workspace_enabled: bool,
    metadata: SessionLibrarySnapshot,
    pub catalog: SessionCatalog,
    pub scanner: SessionScanner,
    pub query: String,
    scope: ConversationScope,
    provider: Option<SessionProvider>,
    // The shortcut temporarily overrides exactly these two filters. Other
    // edits made while browsing Codex conversations survive the round trip.
    before_codex: Option<(ConversationScope, Option<SessionProvider>)>,
    pub status: Option<SessionStatus>,
    pub live_only: bool,
    pub pinned_only: bool,
    pub recent_only: bool,
    pub archive: SessionArchiveFilter,
    pub store: SessionLibraryStore,
    pub preflight: SessionPreflight,
    pending_confirm: Option<SessionKey>,
    resume_warning: Option<ResumeWarning>,
    pub project: Option<PathBuf>,
    pub project_only: bool,
    pub project_selection: Option<PathBuf>,
    pub show_projects: bool,
    pub sort: SessionSort,
    search_index: SessionSearchIndex,
    visible: Vec<usize>,
    page: usize,
    codex_count: usize,
    observed_count: usize,
    projects: Vec<SessionProjectSummary>,
    query_error: Option<String>,
    /// A refused, implausibly large search paste; the previous search stays.
    query_notice: Option<String>,
    /// The user's own change awaiting its write, with the identity it changed.
    own_change: Option<(SessionKey, OwnChange)>,
    /// Why the detached selection left the view, when the user's own change
    /// moved it; the generic explanation is shown otherwise.
    left_view: Option<&'static str>,
    editor: Option<OrganizationEditor>,
    bulk_mode: bool,
    checked: HashSet<SessionKey>,
    bulk_epoch: std::sync::Arc<()>,
    bulk_tag: String,
    bulk_notice: Option<String>,
    bulk_saving: bool,
    bulk_saved_count: usize,
    /// The user's chosen identity. It may be hidden by a refresh or filter;
    /// a background refresh never replaces it with another conversation.
    pub selected: Option<SessionKey>,
    pub notice: Option<String>,
    bindings: HashMap<OpenSessionKey, usize>,
    desktop_bridge: Option<jterm_core::desktop_sessions::Bridge>,
    /// Periodic background refresh continues the explicit refresh made when
    /// the manager opens; it stops when the manager closes.
    auto_refresh: bool,
}

impl Default for SessionLibrary {
    fn default() -> Self {
        let mut state = Self::with_store(SessionLibraryStore::new());
        state.workspace_enabled = true;
        state
    }
}
impl SessionLibrary {
    pub(crate) fn owns_terminal(&self, terminal_id: usize) -> bool {
        self.bindings.values().any(|id| *id == terminal_id)
    }

    pub(crate) fn delete_cli_session(
        &mut self,
        target: &WorkspaceCliDeletion,
    ) -> Result<(), String> {
        let session = self
            .catalog
            .sessions
            .iter()
            .find(|session| same_launch_target(session, &target.session))
            .ok_or("This session source changed. Refresh before deleting it.")?;
        if self
            .workspace
            .row(session)
            .is_some_and(|row| row.runtime.is_live())
            || !self.catalog.live_pids(session).is_empty()
        {
            return Err("Stop the running CLI session before deleting it.".into());
        }
        self.workspace.delete(target.id.clone(), session.clone())
    }

    pub(crate) fn settle_cli_deletions(
        &mut self,
    ) -> Vec<Result<jterm_core::agent_workspace::ConversationId, String>> {
        let updates = self.workspace.take_deletion_updates();
        if updates.iter().any(Result::is_ok) {
            for id in updates.iter().filter_map(|result| result.as_ref().ok()) {
                self.tools.retire_conversation(id);
            }
            self.replace_catalog(self.catalog.clone());
            self.scanner.refresh();
        }
        updates
    }

    pub(crate) fn metadata(&self) -> &SessionLibrarySnapshot {
        if self.workspace_enabled && !self.workspace.rows.is_empty() {
            &self.metadata
        } else {
            self.store.snapshot()
        }
    }
    pub(crate) fn refresh_workspace_metadata(&mut self) {
        self.metadata = self
            .workspace
            .projection(&self.catalog, self.store.snapshot());
        self.reconcile();
    }
    fn shared_target(&self, key: &SessionKey) -> Result<AgentSession, String> {
        const CHOOSE: &str =
            "Choose the exact source in the workspace sidebar before organizing this conversation.";
        let source = self
            .workspace_source
            .as_ref()
            .filter(|source| source.0 == key.0 && source.1 == key.1);
        // A refresh can leave a different profile as the only remaining match.
        // Never reinterpret a missing or hidden selection as that conversation.
        if source.is_some() && self.selected.as_ref() == Some(key) {
            return self
                .selected_session()
                .cloned()
                .ok_or_else(|| CHOOSE.into());
        }
        let mut candidates = self
            .catalog
            .sessions
            .iter()
            .filter(|session| session.provider == key.0 && session.id == key.1);
        let session = candidates.next().ok_or(CHOOSE)?;
        if candidates.next().is_some()
            || source.is_some_and(|source| {
                crate::workspace_sessions_bridge::source_profile(session) != source.2
            })
        {
            return Err(CHOOSE.into());
        }
        Ok(session.clone())
    }
    pub(crate) fn shared_pin(&mut self, key: &SessionKey, pinned: bool) -> Result<(), String> {
        let target = self.shared_target(key)?;
        self.workspace.set_pinned(&target, pinned)
    }
    pub(crate) fn shared_archive(
        &mut self,
        key: &SessionKey,
        archived: bool,
    ) -> Result<(), String> {
        let target = self.shared_target(key)?;
        self.workspace.set_archived(&target, archived)
    }
    fn shared_details(&mut self, key: &SessionKey, title: &str, tags: &str) -> Result<(), String> {
        let target = self.shared_target(key)?;
        self.workspace.set_details(&target, title, tags)
    }
    fn shared_batch(
        &mut self,
        keys: &[SessionKey],
        action: &SessionBatchAction,
    ) -> Result<usize, String> {
        let sessions = keys
            .iter()
            .map(|key| self.shared_target(key))
            .collect::<Result<Vec<_>, _>>()?;
        self.workspace.apply_batch(&sessions, action)
    }
    fn organization_busy(&self) -> bool {
        if self.workspace_enabled {
            self.workspace.busy()
        } else {
            self.store.is_saving()
        }
    }
    fn organization_error(&self) -> Option<&str> {
        if self.workspace_enabled {
            self.workspace.notice.as_deref()
        } else {
            self.store.error()
        }
    }
    fn workspace_filter(&self) -> jterm_core::agent_workspace::WorkspaceFilter {
        let mut query = self.query.clone();
        self.scope.qualify(&mut query);
        if let Some(provider) = self.provider {
            query.push_str(&format!(
                " provider:{}",
                provider.label().to_ascii_lowercase()
            ));
        }
        if self.status == Some(SessionStatus::Waiting) {
            query.push_str(" is:attention");
        }
        if self.pinned_only {
            query.push_str(" is:pinned");
        }
        if self.archive == SessionArchiveFilter::Archived {
            query.push_str(" is:archived");
        }
        if let Some(project) = self.filter_project() {
            let quoted = serde_json::to_string(&project.to_string_lossy()).unwrap_or_default();
            query.push_str(&format!(" project:{quoted}"));
        }
        jterm_core::agent_workspace::WorkspaceFilter {
            query,
            live_only: self.live_only,
            include_archived: self.archive != SessionArchiveFilter::Active,
            ..Default::default()
        }
    }

    fn workspace_search_query(&self) -> String {
        if self.query.trim().is_empty() {
            return String::new();
        }
        let mut query = self.workspace_filter().query;
        if self.live_only {
            query.push_str(" is:live");
        }
        query
    }

    fn update_workspace_search(&mut self) {
        let query = self.workspace_search_query();
        self.tools
            .set_search(&query, None, self.archive != SessionArchiveFilter::Active);
    }

    fn has_workspace_filters(&self) -> bool {
        self.scope != ConversationScope::All
            || !self.query.trim().is_empty()
            || self.provider.is_some()
            || self.status.is_some()
            || self.live_only
            || self.pinned_only
            || self.archive != SessionArchiveFilter::Active
            || self.filter_project().is_some()
    }

    fn filter_project(&self) -> Option<&std::path::Path> {
        self.project_selection.as_deref().or_else(|| {
            self.project_only
                .then_some(self.project.as_deref())
                .flatten()
        })
    }

    fn project_workspace_rows(
        &self,
        kind: ConversationKind,
        filter: &jterm_core::agent_workspace::WorkspaceFilter,
        rows: &[jterm_core::agent_workspace::WorkspaceRow],
    ) -> Vec<jterm_core::agent_workspace::WorkspaceRow> {
        if !self.scope.includes(kind) {
            return Vec::new();
        }
        let mut result = filter.project(rows);
        if let Some(project) = self.filter_project() {
            result.retain(|row| std::path::Path::new(&row.cwd).starts_with(project));
        }
        result
    }

    fn restore_workspace_scope(&mut self) {
        if let Some((scope, provider)) = self.before_codex.take() {
            self.scope = scope;
            self.provider = provider;
        }
    }

    pub(crate) fn set_codex_cli_only(&mut self, enabled: bool) {
        // A long project picker can push the scope and results out of view.
        // Keep the selected directory, but dismiss the chooser itself.
        self.show_projects = false;
        if enabled == self.before_codex.is_some() {
            self.cancel_confirmation();
            return;
        }
        if enabled {
            self.before_codex = Some((self.scope, self.provider));
            self.scope = ConversationScope::Cli;
            self.provider = Some(SessionProvider::Codex);
        } else {
            self.restore_workspace_scope();
        }
        self.apply_filters();
    }

    pub(crate) fn set_workspace_scope(&mut self, scope: ConversationScope) {
        self.restore_workspace_scope();
        self.scope = scope;
        self.apply_filters();
    }

    pub(crate) fn set_provider(&mut self, provider: Option<SessionProvider>) {
        self.restore_workspace_scope();
        self.provider = provider;
        self.apply_filters();
    }

    pub(crate) fn set_workspace_activity(&mut self, activity: WorkspaceActivity) {
        self.live_only = matches!(activity, WorkspaceActivity::Running);
        self.status =
            matches!(activity, WorkspaceActivity::Attention).then_some(SessionStatus::Waiting);
        if self.status.is_some() {
            self.missions.controller.refresh();
        }
        self.apply_filters();
    }

    fn workspace_visible(&self) -> Vec<usize> {
        self.workspace_visible_by(|session| self.workspace.row(session))
    }

    fn workspace_candidates<'a>(
        &'a self,
        row_for: impl Fn(&AgentSession) -> Option<&'a jterm_core::agent_workspace::WorkspaceRow> + 'a,
        candidate: impl Fn(&AgentSession) -> bool + 'a,
    ) -> Option<impl Iterator<Item = (usize, bool)> + 'a> {
        use jterm_core::agent_workspace::WorkspaceQuery;
        if !self.scope.includes(ConversationKind::Cli) {
            return None;
        }
        let filter = self.workspace_filter();
        let query = WorkspaceQuery::parse(&filter.query).ok()?;
        let query_archived = query.includes_archived();
        let project = self.filter_project();
        // For a type/provider shortcut there is no need to decode the native
        // ID and lowercase every title, tag and preview on each redraw.
        // Pin, attention and activity are already checked against live facts.
        let scope_only = self.query.trim().is_empty()
            && project.is_none()
            && self.archive != SessionArchiveFilter::Archived;
        let matches_indexed = move |row: &WorkspaceRow| {
            if query.is_empty() {
                return true;
            }
            if !scope_only {
                return query.matches(row);
            }
            self.scope.includes(row.kind)
                && self
                    .provider
                    .is_none_or(|provider| row.provider.eq_ignore_ascii_case(provider.label()))
        };
        let live = std::cell::OnceCell::new();
        Some(
            self.catalog
                .sessions
                .iter()
                .enumerate()
                .filter_map(move |(index, session)| {
                    if !candidate(session) {
                        return None;
                    }
                    if self
                        .provider
                        .is_some_and(|provider| provider != session.provider)
                        || project.is_some_and(|project| !session.cwd.starts_with(project))
                    {
                        return None;
                    }

                    // Resolve the exact source once. Native IDs may repeat across profiles.
                    let row = row_for(session);
                    let pinned = row.is_some_and(|row| row.pinned);
                    let archived = session.archived || row.is_some_and(|row| row.archived);
                    if (self.pinned_only && !pinned)
                        || (self.archive == SessionArchiveFilter::Active
                            && archived
                            && !query_archived)
                        || (self.archive == SessionArchiveFilter::Archived && !archived)
                        || self.status.is_some_and(|status| match status {
                            SessionStatus::Waiting => {
                                row.is_none_or(|row| row.attention().is_none())
                            }
                            _ => status != session.status,
                        })
                    {
                        return None;
                    }

                    // Shared runtime is authoritative. Only unindexed sessions fall back
                    // to the scanner's process observations and plain metadata search.
                    let matches = match row {
                        Some(row) => {
                            (!filter.live_only || row.runtime.is_live()) && matches_indexed(row)
                        }
                        None => {
                            (!filter.live_only
                                || live
                                    .get_or_init(|| live_session_keys(&self.catalog))
                                    .contains(&(session.provider, session.id.as_str())))
                                && (self.query.trim().is_empty()
                                    || session.matches_query(&self.query))
                        }
                    };
                    matches.then_some((index, pinned))
                }),
        )
    }

    fn workspace_order(&self, &(index, pinned): &(usize, bool)) -> (bool, std::cmp::Reverse<u64>) {
        (
            !pinned,
            std::cmp::Reverse(self.catalog.sessions[index].updated_at_ms),
        )
    }

    // Single-row actions use the same ordering as the sidebar without building
    // and sorting the entire projection or looking up unrelated workspace rows.
    fn workspace_find(&self, candidate: impl Fn(&AgentSession) -> bool) -> Option<&AgentSession> {
        self.workspace_candidates(|session| self.workspace.row(session), candidate)?
            .min_by_key(|item| self.workspace_order(item))
            .map(|(index, _)| &self.catalog.sessions[index])
    }

    fn workspace_visible_by<'a>(
        &'a self,
        row_for: impl Fn(&AgentSession) -> Option<&'a jterm_core::agent_workspace::WorkspaceRow> + 'a,
    ) -> Vec<usize> {
        let Some(candidates) = self.workspace_candidates(row_for, |_| true) else {
            return Vec::new();
        };
        let mut visible: Vec<_> = candidates.collect();
        // Keep catalog order for ties and avoid source lookups in the comparator.
        visible.sort_by_key(|item| self.workspace_order(item));
        visible.into_iter().map(|(index, _)| index).collect()
    }
    pub(crate) fn workspace_reference_current(&self, reference: &WorkspaceSessionRef) -> bool {
        self.catalog_epoch == reference.epoch
            && self
                .workspace_find(|session| same_launch_target(session, &reference.session))
                .is_some()
    }

    pub(crate) fn pin_workspace_session(&mut self, reference: &WorkspaceSessionRef) {
        if !self.workspace_reference_current(reference) {
            return;
        }
        let session = &reference.session;
        let pinned = !self.workspace.pinned(session);
        self.notice = self.workspace.set_pinned(session, pinned).err();
    }

    fn with_store(store: SessionLibraryStore) -> Self {
        Self {
            tools: Default::default(),
            delete_confirmation: None,
            context: Default::default(),
            review: Default::default(),
            remote: Default::default(),
            missions: Default::default(),
            context_inputs: Default::default(),
            context_input_focused: false,
            menu_open: false,
            menu_epoch: 0,
            open: false,
            workspace_pending: false,
            workspace_task: None,
            task_read_positions: HashMap::new(),
            workspace_scroll: Default::default(),
            workspace_revealed: false,
            catalog_epoch: 0,
            workspace: Default::default(),
            workspace_source: None,
            workspace_enabled: false,
            metadata: Default::default(),
            catalog: SessionCatalog::default(),
            scanner: SessionScanner::new(),
            query: String::new(),
            scope: ConversationScope::All,
            provider: None,
            before_codex: None,
            status: None,
            live_only: false,
            pinned_only: false,
            recent_only: false,
            archive: SessionArchiveFilter::default(),
            store,
            preflight: SessionPreflight::new(),
            pending_confirm: None,
            resume_warning: None,
            project: None,
            project_only: false,
            project_selection: None,
            show_projects: false,
            sort: SessionSort::default(),
            search_index: SessionSearchIndex::default(),
            visible: Vec::new(),
            page: 0,
            codex_count: 0,
            observed_count: 0,
            projects: Vec::new(),
            query_error: None,
            query_notice: None,
            own_change: None,
            left_view: None,
            editor: None,
            bulk_mode: false,
            checked: HashSet::new(),
            bulk_epoch: std::sync::Arc::new(()),
            bulk_tag: String::new(),
            bulk_notice: None,
            bulk_saving: false,
            bulk_saved_count: 0,
            selected: None,
            notice: None,
            bindings: HashMap::new(),
            desktop_bridge: None,
            auto_refresh: false,
        }
    }
}

impl SessionLibrary {
    /// Opening, the Refresh button and F5 all do exactly this: rescan the
    /// provider histories, reload the shared library and re-check the
    /// selected conversation. A queued resume or live-session warning is
    /// withdrawn so it is confirmed again against the fresh evidence.
    pub fn refresh(&mut self) {
        self.cancel_confirmation();
        self.auto_refresh = true;
        self.scanner.refresh();
        self.store.refresh();
        // A newly selected target starts its own check; only an unchanged
        // one needs a fresh check, so opening never checks twice.
        if !self.sync_preflight() {
            self.preflight.refresh();
        }
    }

    /// Opening is the user's own action. The selection kept from an earlier
    /// opening stays only while the current filters still list it (the
    /// captured folder may differ, or a live-only CLI may have exited);
    /// otherwise the first match is selected instead of opening on a
    /// detached conversation. Then the same full refresh as Refresh and F5.
    pub(crate) fn open_view(&mut self) {
        self.adopt_listed_selection();
        self.refresh();
    }

    fn adopt_listed_selection(&mut self) {
        self.project_query();
        if self.selected_position().is_none() {
            self.selected = self.first_visible_key();
        }
        self.left_view = None;
        self.sync_page();
    }

    /// The user's own search edit. The complete text goes to the shared
    /// parser: truncating could drop a trailing `-tag:` exclusion and widen
    /// the results, so text over core's limit stays visible with core's
    /// explanation and no matches. Only an implausible paste is refused,
    /// keeping the previous search. Returns whether the search changed.
    pub(crate) fn set_query(&mut self, query: String) -> bool {
        if query.len() > QUERY_INPUT_LIMIT {
            self.query_notice = Some(format!(
                "That search is far over the {SESSION_QUERY_MAX_BYTES}-byte limit. Your previous search was kept."
            ));
            return false;
        }
        self.query_notice = None;
        if self.query == query {
            return false;
        }
        self.query = query;
        self.apply_filters();
        true
    }

    /// Remember the user's own change to `key` until its write settles; if
    /// it then took the selected conversation out of the view, the detached
    /// selection says why instead of blaming another window.
    pub(crate) fn note_own_change(&mut self, key: SessionKey, change: OwnChange) {
        self.own_change = Some((key, change));
    }

    pub fn poll(&mut self) -> bool {
        self.context.poll();
        self.review.poll();
        self.remote.poll();
        self.missions.poll();
        if let Some(draft) = self.context.draft() {
            self.context_inputs.sync(draft);
        }
        self.update_workspace_search();
        self.tools.poll();
        let old_page = self.page;
        if let Some(catalog) = self.scanner.poll() {
            self.replace_catalog(catalog);
        }
        if self.store.poll() {
            self.refresh_workspace_metadata();
        }
        // The user's own change settled. The selection is never retargeted;
        // if the change took it out of the view, say so and where it went.
        let organization_busy = self.organization_busy();
        if let Some((key, change)) = self.own_change.take_if(|_| !organization_busy) {
            if self.organization_error().is_none()
                && self.selected.as_ref() == Some(&key)
                && self.selected_position().is_none()
            {
                self.left_view = Some(change.left_view());
            }
        }
        // `is_saving` covers only this window's own writes until `poll`
        // acknowledges them; the periodic read-only reload never counts.
        if self.bulk_saving && !self.organization_busy() {
            self.bulk_saving = false;
            self.bulk_notice = Some(self.organization_error().map(str::to_owned).unwrap_or_else(
                || format!("Saved changes for {} conversations.", self.bulk_saved_count),
            ));
            self.retire_bulk();
        }
        if self.editor.as_ref().is_some_and(|editor| editor.saving) && !self.organization_busy() {
            if let Some(error) = self.organization_error().map(str::to_owned) {
                if let Some(editor) = &mut self.editor {
                    editor.saving = false;
                    editor.notice = Some(error.to_owned());
                }
            } else {
                self.editor = None;
            }
        }
        self.sync_preflight();
        self.preflight.poll();
        // Measured from the end of the previous scan: a scan slower than the
        // interval never triggers back-to-back rescans, and the library file
        // is reloaded only alongside a scan that actually starts.
        if self.auto_refresh && self.scanner.refresh_if_idle_for(AUTO_REFRESH_INTERVAL) {
            self.store.refresh();
        }
        old_page != self.page
    }

    pub fn replace_catalog(&mut self, mut catalog: SessionCatalog) -> bool {
        catalog
            .sessions
            .retain(|session| !self.workspace.is_deleted(session));
        if self.catalog == catalog {
            return false;
        }
        self.catalog_epoch = self.catalog_epoch.wrapping_add(1);
        self.catalog = catalog;
        self.search_index = SessionSearchIndex::new(&self.catalog);
        self.codex_count = self
            .catalog
            .sessions
            .iter()
            .filter(|s| s.provider == SessionProvider::Codex)
            .count();
        let live = live_session_keys(&self.catalog);
        self.observed_count = self
            .catalog
            .sessions
            .iter()
            .filter(|s| live.contains(&(s.provider, s.id.as_str())))
            .count();
        self.reconcile();
        true
    }

    #[cfg(test)]
    pub fn filtered(&self) -> Vec<&AgentSession> {
        self.visible_sessions(0..self.visible.len()).collect()
    }

    /// Listed conversations in display order, without collecting the list.
    fn visible_sessions(
        &self,
        range: std::ops::Range<usize>,
    ) -> impl Iterator<Item = &AgentSession> + '_ {
        self.visible[range]
            .iter()
            .filter_map(|index| self.catalog.sessions.get(*index))
    }

    fn first_visible_key(&self) -> Option<SessionKey> {
        let first = self.visible_sessions(0..self.visible.len()).next();
        first.map(session_key)
    }

    /// The display positions of the current page.
    fn page_range(&self) -> std::ops::Range<usize> {
        let start = (self.page * PAGE_SIZE).min(self.visible.len());
        start..(start + PAGE_SIZE).min(self.visible.len())
    }

    /// The selected conversation while it is listed. A hidden selection
    /// returns `None`, which disables resume, copy and organization.
    pub fn selected_session(&self) -> Option<&AgentSession> {
        if let Some(source) = &self.workspace_source {
            if self
                .selected
                .as_ref()
                .is_some_and(|key| key.0 == source.0 && key.1 == source.1)
            {
                return self.workspace_find(|session| {
                    session.provider == source.0
                        && session.id == source.1
                        && crate::workspace_sessions_bridge::source_profile(session) == source.2
                });
            }
        }
        let key = self.selected.as_ref()?;
        self.visible_sessions(0..self.visible.len())
            .find(|session| session.provider == key.0 && session.id == key.1)
    }

    /// The listed selection's identity, for keyboard-initiated actions.
    pub(crate) fn selected_key(&self) -> Option<SessionKey> {
        self.selected_session().map(session_key)
    }

    /// A selection that a refresh or filter removed from the list. It stays
    /// selected (never silently replaced) until the user chooses again.
    pub(crate) fn selection_hidden(&self) -> bool {
        self.selected.is_some() && self.selected_position().is_none()
    }

    /// Re-project after a catalog, library or background change. A refresh
    /// never retargets the selection: a selected identity that left the list
    /// stays selected but hidden, and its armed resume is withdrawn by
    /// `sync_preflight`. Only an empty selection adopts the first row.
    pub fn reconcile(&mut self) {
        self.project_query();
        if self.selected.is_none() {
            self.selected = self.first_visible_key();
        }
        self.sync_page();
        self.sync_preflight();
    }

    /// The user's own search, filter, scope, sort or Clear filters. The best
    /// match is selected, as in the other terminals: the user just chose a
    /// different list, so type-then-Enter resumes its top hit. Only a
    /// background refresh keeps a selection (see `reconcile`).
    pub(crate) fn apply_filters(&mut self) {
        self.update_workspace_search();
        self.cancel_confirmation();
        self.project_query();
        self.selected = self.first_visible_key();
        self.sync_page();
        self.sync_preflight();
    }

    fn sync_page(&mut self) {
        let last = self.visible.len().saturating_sub(1) / PAGE_SIZE;
        self.page = match self.selected_position() {
            Some(position) => position / PAGE_SIZE,
            // A hidden selection keeps the page the user was reading.
            None => self.page.min(last),
        };
    }

    fn project_query(&mut self) {
        self.query_error = SessionSearchIndex::query_error(&self.query);
        self.projects = self.search_index.projects(self.metadata());
        self.visible = self.search_index.query_with_library(
            &SessionQuery {
                text: &self.query,
                provider: self.provider,
                status: self.status,
                live_only: self.live_only,
                project: self.project_selection.as_deref().or_else(|| {
                    self.project_only
                        .then_some(self.project.as_deref())
                        .flatten()
                }),
                sort: self.sort,
            },
            self.metadata(),
            SessionLibraryFilter {
                pinned_only: self.pinned_only,
                recent_only: self.recent_only,
                pinned_first: true,
                archive: self.archive,
            },
        );
    }

    /// Withdraw an armed resume and any live-session warning. Every explicit
    /// navigation, filter, refresh or organization action goes through here.
    pub fn cancel_confirmation(&mut self) {
        self.workspace_pending = false;
        self.pending_confirm = None;
        self.resume_warning = None;
    }

    /// Escape first withdraws a live-session warning (and the resume it
    /// guarded) before it closes the manager. Returns whether it did.
    pub(crate) fn cancel_resume_warning(&mut self) -> bool {
        if self.resume_warning.take().is_none() {
            return false;
        }
        self.pending_confirm = None;
        self.notice = Some("Resume cancelled.".into());
        true
    }

    /// The live-session warning for the listed selection, if one is showing.
    pub(crate) fn resume_warning(&self) -> Option<&ResumeWarning> {
        let warning = self.resume_warning.as_ref()?;
        self.selected_session()
            .is_some_and(|session| session.provider == warning.key.0 && session.id == warning.key.1)
            .then_some(warning)
    }

    /// Gate one resume request. A conversation that the latest scan observed
    /// running in another CLI first only shows the warning; a second explicit
    /// request for that exact identity (Resume anyway) is admitted. Returns
    /// whether the resume may be armed.
    pub(crate) fn admit_resume(&mut self, session: &AgentSession) -> bool {
        let key = session_key(session);
        if jterm_core::agent_workspace::managed_session_running(session) {
            return true;
        }
        let Some(text) = self.catalog.resume_conflict(session) else {
            self.resume_warning = None;
            return true;
        };
        if let Some(warning) = self
            .resume_warning
            .as_mut()
            .filter(|warning| warning.key == key)
        {
            warning.text = text;
            // A repeat this soon is the rest of a double-click or a quick
            // double Enter, not a decision about the warning it just raised.
            return warning.shown_at.elapsed() >= SESSION_RESUME_ANYWAY_DELAY;
        }
        self.pending_confirm = None;
        self.notice = None;
        self.resume_warning = Some(ResumeWarning {
            key,
            text,
            shown_at: Instant::now(),
        });
        false
    }

    /// The pending attempt ended without a spawn (its check failed, the
    /// launch failed, or its conversation is no longer the listed
    /// selection). A "Resume anyway" covers only the attempt it started, so
    /// both are withdrawn and the next Resume warns again.
    pub(crate) fn abandon_resume(&mut self, notice: Option<String>) {
        self.pending_confirm = None;
        self.resume_warning = None;
        if notice.is_some() {
            self.notice = notice;
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.auto_refresh = false;
        self.cancel_confirmation();
        self.editor = None;
        self.bulk_mode = false;
        self.retire_bulk();
        self.preflight.select(None);
    }

    pub(crate) fn editing(&self) -> bool {
        self.editor.is_some() || self.bulk_mode
    }

    fn retire_bulk(&mut self) {
        self.bulk_epoch = std::sync::Arc::new(());
    }

    fn accepts_bulk(&self, reference: &BatchRef) -> bool {
        self.open
            && self.bulk_mode
            && !self.bulk_saving
            && self.editor.is_none()
            && std::sync::Arc::ptr_eq(&self.bulk_epoch, &reference.epoch)
    }

    fn batch_reference(&self) -> BatchRef {
        let mut keys: Vec<_> = self.checked.iter().cloned().collect();
        keys.sort_by(|a, b| (a.0.label(), &a.1).cmp(&(b.0.label(), &b.1)));
        BatchRef {
            epoch: self.bulk_epoch.clone(),
            keys: keys.into(),
        }
    }

    fn page_keys(&self) -> Vec<SessionKey> {
        self.visible_sessions(self.page_range())
            .map(session_key)
            .collect()
    }

    #[cfg(test)]
    fn page_reference(&self) -> BatchRef {
        self.page_reference_for(self.page_keys())
    }

    fn page_reference_for(&self, keys: Vec<SessionKey>) -> BatchRef {
        BatchRef {
            epoch: self.bulk_epoch.clone(),
            keys: keys.into(),
        }
    }

    pub(crate) fn toggle_bulk(&mut self) {
        if !self.open || self.editor.is_some() || self.bulk_saving {
            return;
        }
        self.bulk_mode = !self.bulk_mode;
        self.cancel_confirmation();
        self.retire_bulk();
    }

    pub(crate) fn check_session(&mut self, reference: &BatchRef, key: SessionKey, checked: bool) {
        if !self.accepts_bulk(reference) || !self.page_keys().contains(&key) {
            return;
        }
        if checked && !self.checked.contains(&key) && self.checked.len() >= SESSION_BATCH_LIMIT {
            self.bulk_notice = Some(format!(
                "Select at most {SESSION_BATCH_LIMIT} conversations per batch."
            ));
            return;
        }
        if checked {
            self.checked.insert(key);
        } else {
            self.checked.remove(&key);
        }
        self.bulk_notice = None;
        self.retire_bulk();
    }

    pub(crate) fn select_visible(&mut self, reference: &BatchRef) {
        if !self.accepts_bulk(reference) || self.page_keys().as_slice() != reference.keys.as_ref() {
            return;
        }
        let additional = reference
            .keys
            .iter()
            .filter(|key| !self.checked.contains(*key))
            .count();
        if self.checked.len() + additional > SESSION_BATCH_LIMIT {
            self.bulk_notice = Some(format!(
                "This page would exceed the {SESSION_BATCH_LIMIT}-conversation limit. Clear the selection or choose individual rows."
            ));
            return;
        }
        self.checked.extend(reference.keys.iter().cloned());
        self.bulk_notice = None;
        self.retire_bulk();
    }

    pub(crate) fn clear_checked(&mut self, reference: &BatchRef) {
        if !self.accepts_bulk(reference) {
            return;
        }
        self.checked.clear();
        self.bulk_notice = None;
        self.retire_bulk();
    }

    pub(crate) fn edit_bulk_tag(&mut self, reference: &BatchRef, value: String) {
        if !self.accepts_bulk(reference) {
            return;
        }
        if value.len() > BULK_TAG_INPUT_LIMIT {
            self.bulk_notice =
                Some("The tag exceeds the input limit. Your existing draft was kept.".into());
            return;
        }
        self.bulk_tag = value;
        self.bulk_notice = None;
    }

    pub(crate) fn apply_batch(&mut self, reference: &BatchRef, action: SessionBatchAction) {
        if !self.accepts_bulk(reference)
            || reference.keys.is_empty()
            || reference.keys.len() != self.checked.len()
            || !reference.keys.iter().all(|key| self.checked.contains(key))
        {
            return;
        }
        if matches!(&action, SessionBatchAction::AddTag(tag) | SessionBatchAction::RemoveTag(tag) if tag != &self.bulk_tag)
        {
            return;
        }
        let result = if self.workspace_enabled {
            self.shared_batch(&reference.keys, &action)
        } else {
            self.store.apply_batch(&reference.keys, action)
        };
        match result {
            Ok(count) => {
                if let Some(selected) = self
                    .selected
                    .clone()
                    .filter(|selected| reference.keys.contains(selected))
                {
                    self.note_own_change(selected, OwnChange::Batch);
                }
                self.bulk_saved_count = count;
                self.bulk_saving = true;
                self.bulk_notice = Some(format!("Saving {count} conversations…"));
                self.retire_bulk();
            }
            Err(error) => self.bulk_notice = Some(error),
        }
    }

    pub(crate) fn begin_organization(&mut self, key: &SessionKey) {
        if !self.open || self.editing() {
            return;
        }
        let Some(session) = self
            .selected_session()
            .filter(|session| session.provider == key.0 && session.id == key.1)
        else {
            return;
        };
        let title = session.title.clone();
        let facts = self.metadata().facts(key.0, &key.1);
        let alias = facts.alias.unwrap_or_default().to_owned();
        let tags = facts.tags.join(", ");
        self.cancel_confirmation();
        let mut editor = OrganizationEditor {
            reference: OrganizationRef {
                key: key.clone(),
                epoch: std::sync::Arc::new(()),
            },
            title,
            alias,
            tags,
            notice: None,
            invalid: None,
            saving: false,
        };
        editor.revalidate();
        self.editor = Some(editor);
    }

    fn editor_for(&mut self, reference: &OrganizationRef) -> Option<&mut OrganizationEditor> {
        self.open.then_some(())?;
        self.editor.as_mut().filter(|editor| {
            editor.reference.key == reference.key
                && std::sync::Arc::ptr_eq(&editor.reference.epoch, &reference.epoch)
                && !editor.saving
        })
    }

    pub(crate) fn organization_alias(&mut self, reference: &OrganizationRef, value: String) {
        if let Some(editor) = self.editor_for(reference) {
            // Keep the actual input for validation; never silently rewrite a
            // pasted control character into a different stored title, nor
            // cut a draft at a character count that disagrees with the bytes
            // the shared library admits.
            if value.len() > ALIAS_INPUT_LIMIT {
                editor.notice =
                    Some("That name is far over the limit. Your existing draft was kept.".into());
                return;
            }
            editor.alias = value;
            editor.notice = None;
            editor.revalidate();
        }
    }

    pub(crate) fn organization_tags(&mut self, reference: &OrganizationRef, value: String) {
        if let Some(editor) = self.editor_for(reference) {
            if value.len() > TAGS_INPUT_LIMIT {
                editor.notice =
                    Some("Those tags are far over the limit. Your existing draft was kept.".into());
                return;
            }
            editor.tags = value;
            editor.notice = None;
            editor.revalidate();
        }
    }

    pub(crate) fn save_organization(&mut self, reference: &OrganizationRef) {
        let Some(editor) = self.editor_for(reference) else {
            return;
        };
        if let Some(invalid) = editor.invalid.clone() {
            editor.notice = Some(invalid);
            return;
        }
        let alias = editor.alias.clone();
        let tags = editor.tags.clone();
        let result = if self.workspace_enabled {
            self.shared_details(&reference.key, &alias, &tags)
        } else {
            self.store
                .set_details(reference.key.0, &reference.key.1, &alias, &tags)
        };
        match result {
            Ok(()) => {
                if let Some(editor) = self.editor.as_mut() {
                    editor.saving = true;
                    editor.notice = None;
                }
                self.note_own_change(reference.key.clone(), OwnChange::Organized);
            }
            Err(error) => {
                if let Some(editor) = self.editor_for(reference) {
                    editor.notice = Some(error);
                }
            }
        }
    }

    pub(crate) fn cancel_organization(&mut self, reference: &OrganizationRef) {
        if self.editor_for(reference).is_some() {
            self.editor = None;
        }
    }

    pub(crate) fn cancel_current_organization(&mut self) {
        if self.bulk_mode && !self.bulk_saving {
            self.bulk_mode = false;
            self.retire_bulk();
        }
        if let Some(reference) = self.editor.as_ref().map(|editor| editor.reference.clone()) {
            self.cancel_organization(&reference);
        }
    }

    /// Bind the installation check to the listed selection. Returns whether
    /// its target changed (which starts a new check).
    pub fn sync_preflight(&mut self) -> bool {
        let selected = self.selected_session().cloned();
        let changed = self.preflight.select(selected.as_ref());
        if changed {
            self.pending_confirm = None;
            self.notice = None;
            if selected.is_some() {
                // A listed selection: any earlier "left this view" is over.
                self.left_view = None;
            }
        }
        // A live-session warning belongs to one listed identity and to the
        // scan evidence behind it. Selecting elsewhere, losing the row, or a
        // scan that no longer observes the process retires it, so a later
        // conflict needs a new explicit confirmation. (Losing the row also
        // changed the preflight target above, which withdrew an armed resume.)
        if let Some(mut warning) = self.resume_warning.take() {
            let text = selected
                .filter(|session| session_key(session) == warning.key)
                .and_then(|session| self.catalog.resume_conflict(&session));
            self.resume_warning = text.map(|text| {
                warning.text = text;
                warning
            });
        }
        changed
    }

    pub fn selected_position(&self) -> Option<usize> {
        let key = self.selected.as_ref()?;
        self.visible.iter().position(|index| {
            let session = &self.catalog.sessions[*index];
            session.provider == key.0 && session.id == key.1
        })
    }

    pub fn step(&mut self, delta: isize) {
        self.cancel_confirmation();
        if self.visible.is_empty() {
            self.selected = None;
            self.page = 0;
            return;
        }
        let last = self.visible.len() as isize - 1;
        let next = match self.selected_position() {
            Some(index) => (index as isize).saturating_add(delta),
            // A hidden selection has no row. A single step enters the page
            // being read at the edge it points to; page and edge moves count
            // from that page instead of from an arbitrary first row.
            None => {
                let page_start = (self.page * PAGE_SIZE) as isize;
                let page_end = page_start.saturating_add(PAGE_SIZE as isize - 1).min(last);
                match delta {
                    0 | 1 => page_start,
                    -1 => page_end,
                    delta if delta > 0 => page_start.saturating_add(delta),
                    delta => page_end.saturating_add(delta),
                }
            }
        }
        .clamp(0, last) as usize;
        let session = &self.catalog.sessions[self.visible[next]];
        self.selected = Some(session_key(session));
        self.page = next / PAGE_SIZE;
        self.sync_preflight();
    }

    pub fn next_sort(&self) -> SessionSort {
        let current = SessionSort::ALL
            .iter()
            .position(|sort| *sort == self.sort)
            .unwrap_or(0);
        SessionSort::ALL[(current + 1) % SessionSort::ALL.len()]
    }

    pub fn clear_filters(&mut self) {
        self.cancel_confirmation();
        self.query.clear();
        self.before_codex = None;
        self.scope = ConversationScope::All;
        self.provider = None;
        self.status = None;
        self.live_only = false;
        self.pinned_only = false;
        self.recent_only = false;
        self.archive = SessionArchiveFilter::default();
        self.project_only = false;
        self.project_selection = None;
        self.show_projects = false;
        self.sort = SessionSort::Relevance;
        self.notice = None;
        self.query_notice = None;
        // Clearing is the user's own change: like any filter edit it selects
        // the first match of the full library.
        self.apply_filters();
    }
}

pub(crate) fn age(timestamp_ms: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let seconds = now.saturating_sub(timestamp_ms) / 1000;
    match seconds {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", seconds / 60),
        3600..=86399 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86400),
    }
}

fn hashtags(tags: &[String]) -> String {
    tags.iter()
        .map(|tag| format!("#{tag}"))
        .collect::<Vec<_>>()
        .join("  ")
}

fn workspace_navigation_key(value: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

const WORKSPACE_NAVIGATION_PANEL_ID: &str = "workspace-navigation-panel";
pub(crate) const WORKSPACE_NAVIGATION_SCROLL_ID: &str = "workspace-session-navigation";
const WORKSPACE_ACTIVE_TERMINAL_ID: &str = "workspace-active-terminal";

pub(crate) fn reveal_workspace_terminal() -> iced::Task<super::Message> {
    crate::block_search_layout::reveal_target(
        WORKSPACE_NAVIGATION_PANEL_ID,
        WORKSPACE_NAVIGATION_SCROLL_ID,
        WORKSPACE_ACTIVE_TERMINAL_ID,
    )
}

// Keyed Column diffs its children directly. When an async catalog inserts a
// scoped row before a text header, that row may receive the old header's tree.
// A homogeneous Column boundary restores Tree::diff's tag checks beneath it;
// the inner scope still retains or retires state by the full conversation ID.
fn workspace_navigation_child<
    'a,
    Message: 'a,
    Theme: 'a,
    Renderer: iced::advanced::Renderer + 'a,
>(
    child: impl Into<iced::Element<'a, Message, Theme, Renderer>>,
) -> iced::Element<'a, Message, Theme, Renderer> {
    iced::widget::Column::with_children([child.into()])
        .width(iced::Length::Fill)
        .into()
}

pub(crate) fn workspace_task_namespace() -> String {
    format!(
        "frost:{}",
        super::Config::config_path()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| "default".into())
    )
}

struct WorkspaceTasks<'a> {
    manager: &'a TaskManager,
    runtime: &'a AgentRuntimeManager,
    namespace: String,
}

impl WorkspaceTasks<'_> {
    fn local_row(&self, task: &AgentTask) -> Option<WorkspaceRow> {
        WorkspaceRow::from_task(
            &self.namespace,
            task,
            DashboardActivity {
                has_agent_terminal: self.runtime.hosted_terminal(task.id).is_some(),
                has_validation_terminal: self.runtime.hosted_validation_terminal(task.id).is_some(),
                has_active_agent_stream: self.manager.has_active_agent_event_stream(task.id),
                native_preparing: self.runtime.has_preparing(task.id),
            },
        )
        .ok()
    }

    fn row(&self, task: &AgentTask) -> Option<WorkspaceRow> {
        self.runtime
            .workspace_row(task.id)
            .or_else(|| self.local_row(task))
    }

    fn by_id(&self, id: TaskId) -> Option<WorkspaceRow> {
        self.row(self.manager.get(id)?)
    }

    fn rows(&self) -> Vec<(TaskId, WorkspaceRow)> {
        self.manager
            .tasks()
            .iter()
            .filter_map(|task| self.row(task).map(|row| (task.id, row)))
            .collect()
    }

    fn projections(&self) -> Vec<WorkspaceRow> {
        self.manager
            .tasks()
            .iter()
            .filter_map(|task| self.row(task))
            .collect()
    }

    fn index_rows(&self) -> Vec<WorkspaceRow> {
        self.manager
            .tasks()
            .iter()
            // The same native snapshot supplies the conversation and a
            // source sequence. The discovery index accepts only unsequenced rows.
            .filter(|task| self.runtime.conversation_id(task.id).is_none())
            .filter_map(|task| self.local_row(task))
            .collect()
    }

    /// Recorded evidence can omit the task ID. A hint shortens the search,
    /// but only the exact hosted or local store identity authorizes a match.
    fn for_conversation(
        &self,
        conversation: &ConversationId,
        hint: Option<TaskId>,
    ) -> Option<TaskId> {
        let matches = |task: &AgentTask| {
            if let Some(hosted) = self.runtime.conversation_id(task.id) {
                hosted == conversation
            } else {
                jterm_core::agent_workspace::task_id(&self.namespace, &task.id.to_string())
                    .is_ok_and(|id| &id == conversation)
            }
        };
        hint.and_then(|id| self.manager.get(id))
            .into_iter()
            .chain(
                self.manager
                    .tasks()
                    .iter()
                    .filter(|task| Some(task.id) != hint),
            )
            .find(|task| matches(task))
            .map(|task| task.id)
    }
}

impl super::Frost {
    fn workspace_tasks(&self) -> WorkspaceTasks<'_> {
        WorkspaceTasks {
            manager: &self.task_manager,
            runtime: &self.agent_runtime,
            namespace: workspace_task_namespace(),
        }
    }

    pub(crate) fn workspace_task_rows(&self) -> Vec<(TaskId, WorkspaceRow)> {
        self.workspace_tasks().rows()
    }

    pub(crate) fn workspace_task_row(&self, id: TaskId) -> Option<WorkspaceRow> {
        self.workspace_tasks().by_id(id)
    }

    pub(crate) fn workspace_task_projections(&self) -> Vec<WorkspaceRow> {
        self.workspace_tasks().projections()
    }

    pub(crate) fn workspace_task_index_rows(&self) -> Vec<WorkspaceRow> {
        self.workspace_tasks().index_rows()
    }

    /// The current conversation, never the last terminal hidden behind a chat.
    pub(crate) fn workspace_selected_row(
        &self,
    ) -> Option<jterm_core::agent_workspace::WorkspaceRow> {
        if self.ai_chats.is_open {
            let id = self
                .ai_chats
                .workspace
                .id_for(self.ai_chats.store.active_id())
                .cloned()?;
            return self
                .ai_chats
                .workspace
                .rows
                .iter()
                .find(|row| row.id == id)
                .cloned();
        }
        if let Some(id) = self.agent_sessions.workspace_task {
            return self.workspace_task_row(id);
        }
        let active = self.sessions.get(self.active)?;
        let session = self
            .agent_sessions
            .catalog
            .sessions
            .iter()
            .find(|session| {
                self.agent_sessions.bindings.get(&open_session_key(session)) == Some(&active.id)
            })?;
        self.agent_sessions.workspace.row(session).cloned()
    }

    pub(crate) fn workspace_has_conversation(&self) -> bool {
        self.ai_chats.is_open
            || self.agent_sessions.workspace_task.is_some()
            || self.workspace_selected_row().is_some()
    }

    pub(crate) fn workspace_evidence_can_open(&self) -> bool {
        use jterm_core::agent_workspace::{ConversationKind, SearchSource};
        let tools = &self.agent_sessions.tools;
        let (Some(hit), Some(document)) = (&tools.selected_hit, &tools.document) else {
            return false;
        };
        if hit.source == SearchSource::ImportedHistory
            || document.conversation != hit.row.id
            || document.event_id != hit.anchor.event_id
            || document.revision != hit.anchor.revision
        {
            return false;
        }
        match hit.row.kind {
            ConversationKind::Api => true,
            ConversationKind::Task => {
                self.config.experimental_task_sidebar
                    && self
                        .workspace_tasks()
                        .for_conversation(&hit.row.id, hit.row.facts.task_id)
                        .is_some()
            }
            ConversationKind::Cli => self.agent_sessions.catalog.sessions.iter().any(|session| {
                self.agent_sessions
                    .workspace
                    .row(session)
                    .is_some_and(|row| row.id == hit.row.id)
            }),
        }
    }

    pub(crate) fn workspace_evidence_action(&mut self) -> Option<super::Message> {
        if !self.workspace_evidence_can_open() {
            return None;
        }
        let hit = self.agent_sessions.tools.selected_hit.clone()?;
        let action = match hit.row.kind {
            jterm_core::agent_workspace::ConversationKind::Api => {
                super::Message::WorkspaceApi(hit.row.id)
            }
            jterm_core::agent_workspace::ConversationKind::Task => {
                let id = self
                    .workspace_tasks()
                    .for_conversation(&hit.row.id, hit.row.facts.task_id)?;
                super::Message::WorkspaceTask(id)
            }
            jterm_core::agent_workspace::ConversationKind::Cli => {
                let session = self
                    .agent_sessions
                    .catalog
                    .sessions
                    .iter()
                    .find(|session| {
                        self.agent_sessions
                            .workspace
                            .row(session)
                            .is_some_and(|row| row.id == hit.row.id)
                    })?
                    .clone();
                self.agent_sessions.clear_filters();
                super::Message::WorkspaceOpenSession(WorkspaceSessionRef {
                    epoch: self.agent_sessions.catalog_epoch,
                    session,
                })
            }
        };
        self.agent_sessions.tools.close_document();
        Some(action)
    }

    pub(crate) fn activate_workspace_session(&mut self, reference: WorkspaceSessionRef) {
        let state = &mut self.agent_sessions;
        if !state.workspace_reference_current(&reference) {
            return;
        }
        state.cancel_confirmation();
        state.selected = Some(session_key(&reference.session));
        state.workspace_source = Some(open_session_key(&reference.session));
        if !state
            .selected_session()
            .is_some_and(|session| same_launch_target(session, &reference.session))
        {
            state.notice = Some(
                "This source changed. Refresh the conversation list before opening it.".into(),
            );
            return;
        }
        state.workspace_pending = true;
        self.resume_agent_session(&session_key(&reference.session));
    }

    pub(crate) fn workspace_expanded(&self) -> bool {
        self.config.agent_workspace_enabled || self.agent_sessions.workspace_revealed
    }

    pub(crate) fn show_codex_cli_conversations(&mut self) -> iced::Task<super::Message> {
        self.native_enter_ownership.lock().claim_held();
        // Reveal the list without dispatching any terminal, file or task action.
        self.reference_navigation_drawer = self.reference_navigation_drawer_required();
        if !self.reference_navigation_drawer && !self.sidebar_open {
            self.sidebar_open = true;
            self.sync_reference_inspector_geometry();
        }
        // A palette search may reveal a collapsed group for this window, but
        // only the heading's explicit toggle changes the saved preference.
        self.agent_sessions.workspace_revealed = !self.config.agent_workspace_enabled;
        self.agent_sessions.set_codex_cli_only(true);
        self.focus_workspace_search()
    }

    pub(crate) fn focus_workspace_search(&mut self) -> iced::Task<super::Message> {
        use iced::widget::{operation, scrollable, Id};
        self.agent_sessions.workspace_scroll = Default::default();
        iced::Task::batch([
            operation::scroll_to(
                Id::new(WORKSPACE_NAVIGATION_SCROLL_ID),
                scrollable::AbsoluteOffset { x: 0.0, y: 0.0 },
            ),
            operation::focus(super::WORKSPACE_SEARCH_INPUT_ID.clone()),
        ])
    }

    pub(crate) fn workspace_navigation(&self) -> iced::Element<'_, super::Message> {
        use super::Message as M;
        use iced::widget::{
            button, checkbox, column, container, mouse_area, pick_list, row, scrollable, text,
            text_input, tooltip,
        };
        use iced::Length;
        use jterm_core::agent_workspace::WorkspaceAction as Action;
        let state = &self.agent_sessions;
        let filter = state.workspace_filter();
        let workspace_error = filter.query_error();
        let size = self.chrome_font_size() * (13.0 / 14.0);
        let visible = self.workspace_expanded();
        let mut list = column![button(
            text(if visible {
                "▾ Agent Workspace"
            } else {
                "▸ Agent Workspace"
            })
            .size(size)
        )
        .on_press(M::AgentWorkspaceToggle)
        .width(Length::Fill)
        .style(button::text)]
        .spacing(8);
        if visible {
            // The project chooser still offers every project when a type is
            // selected. Otherwise avoid building excluded tasks on every repaint.
            let task_rows = if self.config.experimental_task_sidebar
                && (state.show_projects || state.scope.includes(ConversationKind::Task))
            {
                self.workspace_task_projections()
            } else {
                Vec::new()
            };
            list = list
                .push(crate::widget_identity_scope::scope_key(
                    ("workspace-menus", state.menu_epoch),
                    row![
                        pick_list(
                            [
                                Action::NewApiChat.label(),
                                Action::NewTask.label(),
                                Action::NewTerminal.label()
                            ],
                            None::<&str>,
                            |choice| {
                                M::WorkspaceMenuChoice(Box::new(
                                    if choice == Action::NewApiChat.label() {
                                        M::AiChatsNewChat
                                    } else if choice == Action::NewTask.label() {
                                        M::TaskComposerOpen
                                    } else {
                                        M::WorkspaceNewTerminal
                                    },
                                ))
                            }
                        )
                        .placeholder("New")
                        .width(Length::Fixed(7.0 * size))
                        .text_size(size)
                        .on_open(M::WorkspaceMenu(true))
                        .on_close(M::WorkspaceMenu(false)),
                        pick_list(
                            [
                                "Overview and queue",
                                "Session details",
                                "Remote workspace (read-only)"
                            ],
                            None::<&str>,
                            |choice| M::WorkspaceMenuChoice(Box::new(match choice {
                                "Overview and queue" =>
                                    M::ReferenceInspector(crate::native_shell::InspectorTab::Run),
                                "Remote workspace (read-only)" => M::WorkspaceRemoteOpen,
                                _ => M::AgentSessionsToggle,
                            }))
                        )
                        .placeholder("More")
                        .width(Length::Fixed(7.0 * size))
                        .text_size(size)
                        .on_open(M::WorkspaceMenu(true))
                        .on_close(M::WorkspaceMenu(false)),
                    ]
                    .spacing(6)
                    .wrap(),
                ))
                .push(
                    text_input(
                        if state.before_codex.is_some() {
                            "Search Codex CLI"
                        } else {
                            "Search workspace"
                        },
                        &state.query,
                    )
                    .id(super::WORKSPACE_SEARCH_INPUT_ID.clone())
                    .on_input(M::AgentSessionsQuery)
                    // Filtering is live. Enter here must never reach the PTY.
                    .on_submit(M::AgentSessionsSurface)
                    .size(size),
                );
            let project = state
                .filter_project()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "All projects".into());
            list = list.push(
                button(text(format!("{project} ▾")).size(size))
                    .on_press(M::AgentSessionsProjectsToggle)
                    .width(Length::Fill)
                    .style(crate::native_shell::control(false, true)),
            );
            if state.show_projects {
                list = list.push(
                    button(text("All projects").size(size))
                        .on_press(M::WorkspaceProject(None))
                        .style(button::text),
                );
                let projects = project_choices(
                    state
                        .projects
                        .iter()
                        .map(|project| project.root.clone())
                        .chain(
                            self.ai_chats
                                .workspace
                                .rows
                                .iter()
                                .chain(task_rows.iter())
                                .map(|row| PathBuf::from(&row.cwd)),
                        ),
                );
                for project in projects {
                    list = list.push(
                        button(
                            text(crate::review_text::visible_bounded(
                                &project.to_string_lossy(),
                                160,
                            ))
                            .size(size - 1.0),
                        )
                        .on_press(M::WorkspaceProject(Some(project)))
                        .style(button::text),
                    );
                }
            }
            let scope = pick_list(ConversationScope::ALL, Some(state.scope), |scope| {
                M::WorkspaceMenuChoice(Box::new(M::WorkspaceConversationScope(scope)))
            })
            .text_size(size - 1.0)
            .padding([4, 5])
            .on_open(M::WorkspaceMenu(true))
            .on_close(M::WorkspaceMenu(false));
            let codex = state.before_codex.is_some();
            let codex_filter = tooltip(
                button(
                    row![
                        crate::reference_icon::icon(
                            crate::reference_icon::Icon::Terminal,
                            crate::native_shell::header_accent(),
                            size + 3.0,
                        ),
                        text("Codex CLI").size(size - 1.0),
                    ]
                    .spacing(4)
                    .align_y(iced::Alignment::Center),
                )
                .padding([4, 6])
                .style(crate::native_shell::control(codex, false))
                .on_press(M::WorkspaceCodexCliOnly(!codex)),
                text(if codex {
                    "Restore the previous type and provider"
                } else {
                    "Show only Codex CLI conversations in this list"
                })
                .size(size),
                tooltip::Position::Top,
            )
            .style(self.popup_style());
            let archive = pick_list(SessionArchiveFilter::ALL, Some(state.archive), |archive| {
                M::WorkspaceMenuChoice(Box::new(M::AgentSessionsArchiveFilter(archive)))
            })
            .text_size(size - 1.0)
            .padding([4, 5])
            .on_open(M::WorkspaceMenu(true))
            .on_close(M::WorkspaceMenu(false));
            list = list.push(crate::widget_identity_scope::scope_key(
                ("workspace-filters", state.menu_epoch),
                row![
                    codex_filter,
                    scope,
                    archive,
                    checkbox(state.pinned_only)
                        .label("Pinned only")
                        .on_toggle(M::AgentSessionsPinned)
                        .size(size),
                ]
                .spacing(5)
                .wrap(),
            ));
            let activity_button = |label, activity, active| {
                button(text(label).size(size - 1.0))
                    .on_press(M::WorkspaceActivity(activity))
                    .style(crate::native_shell::control(active, false))
            };
            list = list.push(
                row![
                    activity_button(
                        "All activity",
                        WorkspaceActivity::All,
                        !state.live_only && state.status.is_none()
                    ),
                    activity_button("Running", WorkspaceActivity::Running, state.live_only),
                    activity_button(
                        "Needs you",
                        WorkspaceActivity::Attention,
                        state.status == Some(SessionStatus::Waiting)
                    ),
                ]
                .spacing(2)
                .wrap(),
            );
            if state.has_workspace_filters() {
                list = list.push(
                    button(text("Clear filters").size(size - 1.0))
                        .on_press(M::WorkspaceClearFilters)
                        .style(button::text),
                );
            }
            list = list.push(
                button(
                    text(format!(
                        "Missions · {} need review",
                        state.missions.controller.needs_attention()
                    ))
                    .size(size - 1.0),
                )
                .on_press(M::WorkspaceMission(
                    crate::workspace_mission::MissionAction::Open,
                ))
                .style(button::text),
            );
            if let Some(notice) = state
                .notice
                .as_ref()
                .or(state.workspace.notice.as_ref())
                .or(workspace_error.as_ref())
            {
                list = list.push(text(notice.clone()).size(size - 1.0).style(text::danger));
            }
            if state.pending_confirm.is_some() {
                list = list.push(text("Checking conversation…").size(size - 1.0));
            }
            let cli_rows = state.workspace_visible();
            let api_rows = state.project_workspace_rows(
                ConversationKind::Api,
                &filter,
                &self.ai_chats.workspace.rows,
            );
            let projected_tasks =
                state.project_workspace_rows(ConversationKind::Task, &filter, &task_rows);
            if workspace_error.is_none() {
                let task_count = projected_tasks
                    .iter()
                    .filter(|task| task.facts.task_id.is_some())
                    .count();
                list = list.push(
                    text(conversation_summary(
                        cli_rows.len() + api_rows.len() + task_count,
                        state.has_workspace_filters(),
                        state.scope.includes(ConversationKind::Cli) && state.scanner.is_scanning(),
                    ))
                    .size(size - 1.0)
                    .style(text::secondary),
                );
            }
            if !state.tools.query().is_empty() {
                list = list.push(
                    text("HISTORY MATCHES")
                        .size(size - 2.0)
                        .style(text::secondary),
                );
                if state.tools.searching() {
                    list = list.push(text("Searching saved evidence…").size(size - 1.0));
                }
                if let Some(notice) = &state.tools.notice {
                    list = list.push(text(notice).size(size - 1.0).style(text::danger));
                }
                for hit in &state.tools.page.hits {
                    list = list.push(crate::widget_identity_scope::scope_key(
                        ("workspace-evidence", hit.row.id.clone(), hit.anchor.clone()),
                        button(
                            column![
                                text(crate::review_text::visible_bounded(&hit.row.title, 100))
                                    .size(size),
                                text(hit.source.label())
                                    .size(size - 2.0)
                                    .style(text::secondary),
                                text(crate::review_text::visible_bounded(&hit.snippet, 220))
                                    .size(size - 1.0),
                            ]
                            .spacing(3),
                        )
                        .on_press(M::WorkspaceSearchOpen(hit.clone()))
                        .width(Length::Fill)
                        .style(button::text),
                    ));
                }
                if !state.tools.searching() {
                    list = list.push(
                        text(state.tools.page.coverage.label())
                            .size(size - 2.0)
                            .style(text::secondary),
                    );
                    if state.tools.page.hits.is_empty() {
                        list = list
                            .push(text("No indexed history matches this query.").size(size - 1.0));
                    }
                }
                if state.tools.page.next_before.is_some() {
                    list = list.push(
                        button(text("More history matches").size(size - 1.0)).on_press_maybe(
                            (!state.tools.search_loading).then_some(M::WorkspaceSearchMore),
                        ),
                    );
                }
            }
            let mut conversations = iced::widget::keyed::Column::new().spacing(8);
            let live = live_session_keys(&state.catalog);
            let mut group = None;
            for &index in &cli_rows {
                let session = &state.catalog.sessions[index];
                let shared = state.workspace.row(session);
                let pinned = shared.is_some_and(|row| row.pinned);
                if group != Some(pinned) {
                    group = Some(pinned);
                    conversations = conversations.push(
                        workspace_navigation_key(("group", pinned)),
                        workspace_navigation_child(
                            text(if pinned {
                                "PINNED CLI SESSIONS"
                            } else {
                                "CLI SESSIONS"
                            })
                            .size(size - 2.0)
                            .style(text::secondary),
                        ),
                    );
                }
                let key = open_session_key(session);
                let binding = state.bindings.get(&key).copied();
                let selected = !self.ai_chats.is_open
                    && state.workspace_task.is_none()
                    && binding.is_some_and(|id| {
                        self.sessions
                            .get(self.active)
                            .is_some_and(|session| session.id == id)
                    });
                let title = shared.map_or(session.title.as_str(), |row| row.title.as_str());
                let presentation = shared.map(|row| row.presentation());
                let deletion = shared
                    .filter(|row| {
                        !row.runtime.is_live()
                            && !live.contains(&(session.provider, session.id.as_str()))
                    })
                    .map(|row| {
                        M::WorkspaceRequestDeleteCli(WorkspaceCliDeletion {
                            id: row.id.clone(),
                            session: session.clone(),
                        })
                    });
                let status_label = presentation
                    .as_ref()
                    .map(|p| p.status_label.as_str())
                    .unwrap_or("Indexing history");
                let reference = WorkspaceSessionRef {
                    epoch: state.catalog_epoch,
                    session: session.clone(),
                };
                let row = row![
                    button(text(if pinned { "★" } else { "☆" }).size(size))
                        .on_press(M::WorkspacePin(reference.clone()))
                        .style(button::text),
                    button(
                        column![
                            text(crate::review_text::visible_bounded(title, 90)).size(size),
                            text(format!("{} · {}", session.provider.label(), status_label))
                                .size(size - 2.0)
                                .style(text::secondary)
                        ]
                        .spacing(3)
                    )
                    .on_press(M::WorkspaceOpenSession(reference))
                    .width(Length::Fill)
                    .style(if selected {
                        button::primary
                    } else {
                        button::text
                    }),
                    button(text("Delete…").size(size - 2.0))
                        .on_press_maybe(deletion)
                        .style(button::text),
                ]
                .spacing(2);
                let row = if selected {
                    container(row).id(WORKSPACE_ACTIVE_TERMINAL_ID)
                } else {
                    container(row)
                };
                conversations = conversations.push(
                    workspace_navigation_key(("cli", &key)),
                    workspace_navigation_child(crate::widget_identity_scope::scope_key(
                        ("workspace-cli", key),
                        row,
                    )),
                );
            }
            if !api_rows.is_empty() {
                conversations = conversations.push(
                    workspace_navigation_key("api-header"),
                    workspace_navigation_child(
                        text("API CHATS").size(size - 2.0).style(text::secondary),
                    ),
                );
            }
            for chat in &api_rows {
                let selected = self.ai_chats.is_open
                    && self
                        .ai_chats
                        .workspace
                        .id_for(self.ai_chats.store.active_id())
                        == Some(&chat.id);
                let presentation = chat.presentation();
                conversations = conversations.push(
                    workspace_navigation_key(("api", &chat.id.0)),
                    workspace_navigation_child(crate::widget_identity_scope::scope_key(
                        ("workspace-api", chat.id.clone()),
                        row![
                            button(text(if chat.pinned { "★" } else { "☆" }).size(size))
                                .on_press(M::WorkspaceApiPin(chat.id.clone(), !chat.pinned))
                                .style(button::text),
                            button(
                                column![
                                    text(crate::review_text::visible_bounded(&chat.title, 90))
                                        .size(size),
                                    text(presentation.status_label)
                                        .size(size - 2.0)
                                        .style(text::secondary)
                                ]
                                .spacing(3),
                            )
                            .on_press(M::WorkspaceApi(chat.id.clone()))
                            .width(Length::Fill)
                            .style(if selected {
                                button::primary
                            } else {
                                button::text
                            })
                        ]
                        .spacing(2),
                    )),
                );
            }
            if projected_tasks
                .iter()
                .any(|task| task.facts.task_id.is_some())
            {
                conversations = conversations.push(
                    workspace_navigation_key("task-header"),
                    workspace_navigation_child(
                        text("TASK CONVERSATIONS")
                            .size(size - 2.0)
                            .style(text::secondary),
                    ),
                );
                for task in &projected_tasks {
                    let Some(task_id) = task.facts.task_id else {
                        continue;
                    };
                    let presentation = task.presentation();
                    conversations = conversations.push(
                        workspace_navigation_key(("task", &task.id.0)),
                        workspace_navigation_child(crate::widget_identity_scope::scope_key(
                            ("workspace-task", task.id.clone()),
                            button(
                                column![
                                    text(crate::review_text::visible_bounded(&task.title, 90))
                                        .size(size),
                                    text(format!(
                                        "{} · {}",
                                        task.provider, presentation.status_label
                                    ))
                                    .size(size - 2.0)
                                    .style(text::secondary),
                                ]
                                .spacing(3),
                            )
                            .on_press(M::WorkspaceTask(task_id))
                            .width(Length::Fill)
                            .style(
                                if state.workspace_task == Some(task_id) {
                                    button::primary
                                } else {
                                    button::text
                                },
                            ),
                        )),
                    );
                }
            }
            list = list.push(conversations.width(Length::Fill));
        }
        list = list.push(
            text("Terminals")
                .size(size)
                .font(iced::Font {
                    weight: iced::font::Weight::Bold,
                    ..iced::Font::with_name(crate::glass_profile::FONT_SANS)
                })
                .color(iced::Color::from_rgb8(164, 181, 205)),
        );
        let terminal_dock = self.reference_layout().navigation.is_some();
        // Match the navigation container and button padding. Docked,
        // single-pane rows also reserve space for a tab drag handle.
        let label_width = self.reference_navigation_width() - 2.0 * (12.0 + 10.0);
        for (tab_index, tab) in self.tabs.iter().enumerate() {
            let title = self.tab_label(tab_index);
            // Moving panes within a split keeps their existing sidebar order.
            let mut panes = tab.sessions();
            panes.sort_unstable();
            let split = panes.len() > 1;
            let mut terminal_rows: Vec<iced::Element<'_, M>> = Vec::new();
            for (pane, index) in panes.into_iter().enumerate() {
                let session = &self.sessions[index];
                if visible && state.bindings.values().any(|&id| id == session.id) {
                    continue;
                }
                let (prefix, name) = if split {
                    let pane_title = if tab.private_title {
                        "Private".to_owned()
                    } else {
                        session.label()
                    };
                    (format!("Pane {} · ", pane + 1), pane_title)
                } else {
                    (String::new(), title.clone())
                };
                let width = label_width - if !split && terminal_dock { 24.0 } else { 0.0 };
                let editor = crate::jvide_heading::Heading::new(
                    &name,
                    !tab.private_title && (split || tab.title.is_none()),
                );
                let row_title: iced::Element<'_, M> = match editor {
                    Some(heading) => {
                        let short = crate::native_shell::editor_heading(
                            heading,
                            &prefix,
                            width,
                            size,
                            iced::Font::default(),
                        );
                        tooltip(
                            crate::native_shell::editor_sidebar_text(
                                text(format!("{prefix}{short}")),
                                editor,
                            )
                            .size(size)
                            .wrapping(text::Wrapping::None),
                            text(format!("{prefix}{}", heading.tooltip())).size(size),
                            tooltip::Position::Right,
                        )
                        .style(self.popup_style())
                        .into()
                    }
                    _ => text(format!("{prefix}{name}")).size(size).into(),
                };
                let mut label = column![row_title].spacing(2);
                if split && !tab.private_title {
                    if let Some(tab_title) = &tab.title {
                        label = label.push(text(tab_title.as_str()).size(size - 2.0));
                    }
                }
                let selected = !self.ai_chats.is_open
                    && state.workspace_task.is_none()
                    && self.active == index;
                let open = button(label)
                    .on_press(M::WorkspaceTerminal(session.id))
                    .width(Length::Fill)
                    .style(crate::native_shell::control(selected, false));
                let terminal: iced::Element<'_, M> = if !split && terminal_dock {
                    let grip = container(text("⠿").size(size).style(text::secondary))
                        .center_x(24)
                        .center_y(28);
                    row![
                        open,
                        tooltip(
                            mouse_area(grip)
                                .on_press(M::TabDragStart(tab.id))
                                .interaction(iced::mouse::Interaction::Grab),
                            text("Drag tab onto a pane edge").size(size),
                            tooltip::Position::Right,
                        ),
                    ]
                    .align_y(iced::Alignment::Center)
                    .into()
                } else {
                    open.into()
                };
                let terminal = mouse_area(terminal)
                    .on_right_press(M::TabMenuOpen(tab.id, iced::Point::ORIGIN));
                let terminal =
                    container(if self.pane_drag.is_some() || self.dragging_tab.is_some() {
                        terminal.on_release(M::TabDragEnd(tab.id))
                    } else {
                        terminal
                    });
                terminal_rows.push(
                    if selected {
                        terminal.id(WORKSPACE_ACTIVE_TERMINAL_ID)
                    } else {
                        terminal
                    }
                    .into(),
                );
            }
            if !terminal_rows.is_empty() {
                // The rows of a split share one dwell region and timer.
                let rows = mouse_area(column(terminal_rows).spacing(8).width(Length::Fill));
                list = list.push(if self.dragging_tab.is_some() {
                    rows.on_enter(M::TabDragEnterTab(tab.id))
                        .on_exit(M::TabDragLeaveTab(tab.id))
                } else {
                    rows
                });
            }
        }
        container(column![
            scrollable(list)
                .id(WORKSPACE_NAVIGATION_SCROLL_ID)
                .on_scroll(move |viewport| {
                    M::AgentWorkspaceScrolled(visible, viewport.absolute_offset().y)
                })
                .height(Length::Fill),
            self.eva_navigation_avatar(),
        ])
        .id(WORKSPACE_NAVIGATION_PANEL_ID)
        .padding(12)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    pub(crate) fn workspace_cli_delete_confirmation(
        &self,
        target: &WorkspaceCliDeletion,
    ) -> iced::Element<'_, super::Message> {
        use super::Message as M;
        use iced::widget::{
            button, column, container, mouse_area, row, scrollable, stack, text, Space,
        };
        use iced::Length;
        let title = crate::review_text::visible_bounded(
            self.agent_sessions.workspace.title(&target.session),
            180,
        );
        let provider = target.session.provider.label();
        let size = self.chrome_font_size();
        let body = column![
            self.popup_text("Delete CLI session?").size(size + 2.0),
            self.popup_text(format!("Delete “{title}” from Agent Workspace and its history search? The original {provider} history is kept."))
                .size(size).wrapping(text::Wrapping::Word),
            row![
                button(self.popup_text("Cancel").size(size))
                    .on_press(M::WorkspaceCancelDeleteCli)
                    .style(self.ghost_btn_style()),
                Space::new().width(Length::Fill),
                button(self.popup_text("Delete session").size(size))
                    .on_press(M::WorkspaceConfirmDeleteCli)
                    .style(button::danger),
            ].spacing(8),
        ].spacing(12);
        let panel = container(scrollable(body).height(Length::Shrink))
            .width((self.win_size.width - 16.0).clamp(1.0, 410.0))
            .max_height((self.win_size.height - 16.0).max(1.0))
            .padding(14)
            .style(self.popup_style());
        let dismiss = mouse_area(
            container(Space::new())
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .on_press(M::WorkspaceCancelDeleteCli);
        let centered = container(panel)
            .center_x(Length::Fill)
            .center_y(Length::Fill);
        stack![iced::Element::from(dismiss), iced::Element::from(centered)].into()
    }

    /// The live tab this window already resumed for one conversation.
    fn agent_session_tab(&self, key: &SessionKey) -> Option<usize> {
        let session = self
            .agent_sessions
            .selected_session()
            .filter(|session| session_key(session) == *key)?;
        self.agent_sessions
            .bindings
            .get(&open_session_key(session))
            .copied()
            .and_then(|id| self.session_index_by_id(id))
            .filter(|index| !self.sessions[*index].hold_after_exit)
    }

    /// Resume (or switch to) the conversation an action was rendered for.
    /// A stale request for another or hidden identity does nothing.
    pub(crate) fn resume_agent_session(&mut self, key: &SessionKey) {
        if (!self.agent_sessions.open && !self.agent_sessions.workspace_pending)
            || self.agent_sessions.editing()
        {
            return;
        }
        let Some(session) = self
            .agent_sessions
            .selected_session()
            .filter(|session| session_key(session) == *key)
            .cloned()
        else {
            return;
        };
        let key = session_key(&session);
        self.native_enter_ownership.lock().claim_pressed();
        if let Some(index) = self.agent_session_tab(&key) {
            if !self.focus_session(index) {
                self.agent_sessions.open = true;
                self.agent_sessions.notice =
                    Some("The open terminal is no longer available".into());
                return;
            }
            self.tabs[self.active_tab].zoomed = false;
            self.reference_navigation_drawer = false;
            self.record_resumed_agent_session(session.provider, &session.id);
            self.agent_sessions.close();
            self.agent_sessions.workspace_pending = false;
            self.agent_sessions.workspace_task = None;
            self.ai_chats.close(self.config.ai_redact_secrets);
            self.relayout();
            self.refresh_active_context();
            return;
        }
        // Not open here: a CLI observed holding this conversation first only
        // explains the conflict; the next explicit request (Resume anyway)
        // for this exact identity proceeds.
        if !self.agent_sessions.admit_resume(&session) {
            self.agent_sessions.open = true;
            self.agent_sessions.workspace_pending = false;
            return;
        }
        self.agent_sessions.sync_preflight();
        self.agent_sessions.pending_confirm = Some(key);
        self.agent_sessions.notice = None;
        self.agent_sessions.preflight.refresh();
    }

    pub(crate) fn finish_pending_agent_resume(&mut self) {
        if (!self.agent_sessions.open && !self.agent_sessions.workspace_pending)
            || self.agent_sessions.editing()
        {
            self.agent_sessions.pending_confirm = None;
            return;
        }
        let Some(key) = self.agent_sessions.pending_confirm.clone() else {
            return;
        };
        let Some(session) = self
            .agent_sessions
            .selected_session()
            .cloned()
            .filter(|session| session_key(session) == key)
        else {
            self.agent_sessions.abandon_resume(None);
            return;
        };
        if let SessionPreflightState::Unavailable(error) = self.agent_sessions.preflight.state() {
            // The attempt ends here: a later Resume must warn again.
            let error = error.clone();
            self.agent_sessions.abandon_resume(Some(error));
            return;
        }
        let Some(launch) = self
            .agent_sessions
            .preflight
            .ready_launch(&session)
            .cloned()
        else {
            return;
        };
        // A scan that finished while the check ran may have just observed
        // another CLI on this conversation: that needs the same explicit
        // confirmation as a conflict known before arming.
        if !self.agent_sessions.admit_resume(&session) {
            self.agent_sessions.open = true;
            self.agent_sessions.workspace_pending = false;
            return;
        }
        self.agent_sessions.pending_confirm = None;
        self.native_enter_ownership.lock().claim_held();
        self.launch_checked_agent_session(session, key, launch);
    }

    /// Copy the exact user-facing resume command for the conversation the
    /// button was rendered for, including an `env CODEX_HOME=…` prefix when
    /// the history lives in another provider home. It is never the resolved
    /// spawn argv with an absolute PATH. The background check computed it, so
    /// copying never touches the project directory or history file here.
    pub(crate) fn copy_agent_session_command(
        &mut self,
        key: &SessionKey,
    ) -> iced::Task<super::Message> {
        if !self.agent_sessions.open || self.agent_sessions.editing() {
            return iced::Task::none();
        }
        let state = &self.agent_sessions;
        let Some(session) = state
            .selected_session()
            .filter(|session| session_key(session) == *key)
        else {
            return iced::Task::none();
        };
        let command = state.preflight.command(session).map(str::to_owned);
        match command {
            Some(command) => {
                self.push_toast("Copied resume command", super::ToastKind::Success);
                iced::clipboard::write(command)
            }
            None => {
                let notice = match state.preflight.state() {
                    SessionPreflightState::Unavailable(error) => error.clone(),
                    _ => "The resume command is still being checked.".to_owned(),
                };
                self.agent_sessions.notice = Some(notice);
                iced::Task::none()
            }
        }
    }

    fn record_resumed_agent_session(&mut self, _provider: SessionProvider, _id: &str) {
        self.agent_sessions.workspace.refresh();
    }

    pub(crate) fn open_hosted_native_terminal(&mut self, session: AgentSession) {
        let key = open_session_key(&session);
        if let Some(index) = self
            .agent_sessions
            .bindings
            .get(&key)
            .and_then(|id| self.session_index_by_id(*id))
        {
            self.focus_session(index);
            self.reference_navigation_drawer = false;
            self.agent_sessions.workspace_task = None;
            self.ai_chats.close(self.config.ai_redact_secrets);
            self.relayout();
            self.refresh_active_context();
            return;
        }
        match jterm_core::agent_workspace::managed_launch(&session) {
            Ok(launch) => {
                let key = session_key(&session);
                self.launch_checked_agent_session(session, key, launch);
            }
            Err(error) => self.push_toast(error, super::ToastKind::Warning),
        }
    }

    fn launch_checked_agent_session(
        &mut self,
        session: AgentSession,
        _key: SessionKey,
        _launch: SessionLaunch,
    ) {
        let launch = match jterm_core::agent_workspace::managed_launch(&session) {
            Ok(launch) => launch,
            Err(error) => {
                self.agent_sessions.abandon_resume(Some(error));
                return;
            }
        };
        let Some(cwd) = launch.cwd.to_str() else {
            self.agent_sessions
                .abandon_resume(Some("The session directory is not valid UTF-8".into()));
            return;
        };
        let argv: Vec<_> = std::iter::once(launch.program).chain(launch.args).collect();
        match super::Session::spawn_argv(
            &self.config,
            self.next_id,
            self.cols,
            self.rows,
            Some(cwd),
            Some(&argv),
        ) {
            Ok(mut terminal) => {
                // The host attachment executable is Frost itself. The checked
                // provider identity, rather than that wrapper's basename, owns
                // this Codex/Claude transcript's local reading controls.
                terminal.inline_agent_launch = matches!(
                    session.provider,
                    SessionProvider::Codex | SessionProvider::Claude
                );
                terminal
                    .terminal
                    .set_inline_cli_launch(terminal.inline_agent_launch);
                terminal.refresh();
                self.reference_navigation_drawer = false;
                self.agent_sessions
                    .bindings
                    .insert(open_session_key(&session), terminal.id);
                self.record_resumed_agent_session(session.provider, &session.id);
                self.session_diagnostic = None;
                self.next_id += 1;
                let insert = (self.active + 1).min(self.sessions.len());
                self.sessions.insert(insert, terminal);
                super::apply_theme_colors(&mut self.sessions[insert].terminal, &self.theme);
                self.reindex_tabs_after_insert(insert);
                self.open_tab_with(insert);
                self.tabs[self.active_tab].title = Some(format!(
                    "{} · {}",
                    session.provider.label(),
                    self.agent_sessions.metadata().display_title(
                        session.provider,
                        &session.id,
                        &session.title,
                    ),
                ));
                self.agent_sessions.close();
                self.agent_sessions.workspace_pending = false;
                self.agent_sessions.workspace_task = None;
                self.ai_chats.close(self.config.ai_redact_secrets);
                self.agent_sessions.notice = None;
                self.relayout();
                self.refresh_active_context();
                self.save_session_snapshot();
                self.push_toast(
                    format!("Resumed {} in a new tab", session.provider.label()),
                    super::ToastKind::Success,
                );
            }
            // The attempt ends without a CLI: a confirmed live-session
            // warning does not carry over to the next Resume.
            Err(error) => self.agent_sessions.abandon_resume(Some(format!(
                "Could not resume {}: {error}",
                session.provider.label()
            ))),
        }
    }

    pub(crate) fn agent_sessions_scroll_task(&self) -> iced::Task<super::Message> {
        let state = &self.agent_sessions;
        let local = state.selected_position().unwrap_or(0) % PAGE_SIZE;
        let count = state
            .visible
            .len()
            .saturating_sub(state.page * PAGE_SIZE)
            .min(PAGE_SIZE);
        let y = if count <= 1 {
            0.0
        } else {
            local as f32 / (count - 1) as f32
        };
        iced::widget::operation::snap_to(
            super::AGENT_SESSIONS_LIST_ID.clone(),
            iced::widget::operation::RelativeOffset { x: 0.0, y },
        )
    }

    pub(crate) fn agent_sessions_view(&self) -> iced::Element<'_, super::Message> {
        use super::Message as M;
        use iced::widget::{
            button, checkbox, column, container, mouse_area, row, scrollable, stack, text,
            text_input, tooltip, Space,
        };
        use iced::{Element, Length};
        let state = &self.agent_sessions;
        let size = self.chrome_font_size();
        if let Some(editor) = &state.editor {
            let reference = editor.reference.clone();
            let mut alias = text_input("Optional name for this conversation", &editor.alias)
                .id(super::AGENT_SESSIONS_ALIAS_ID.clone())
                .size(size)
                .padding(9);
            let mut tags = text_input("e.g. release, renderer, review", &editor.tags)
                .size(size)
                .padding(9);
            if !editor.saving {
                let alias_ref = reference.clone();
                alias =
                    alias.on_input(move |value| M::AgentSessionsAlias(alias_ref.clone(), value));
                let tags_ref = reference.clone();
                tags = tags.on_input(move |value| M::AgentSessionsTags(tags_ref.clone(), value));
            }
            // Only this window's own pending writes disable Save; the periodic
            // read-only reload of other terminals' changes never flickers it.
            let writable = state.store.is_loaded()
                && !state.store.is_saving()
                && state.store.error().is_none()
                && !editor.saving
                && editor.invalid.is_none();
            let mut form = column![
                text("Organize conversation").size(size + 5.0),
                text(format!("{} · {}", reference.key.0.label(), editor.title))
                    .size(size).style(text::secondary),
                text("Display name").size(size),
                alias,
                text(format!(
                    "Leave blank to use the provider's title. {} / {SESSION_ALIAS_MAX_BYTES} bytes.",
                    editor.alias.len()
                ))
                .size(size - 2.0).style(text::secondary),
                text("Tags").size(size),
                tags,
                text(format!(
                    "Separate tags with commas. Up to {SESSION_TAG_LIMIT} tags, {SESSION_TAG_MAX_BYTES} bytes each."
                ))
                .size(size - 2.0).style(text::secondary),
                text("Names and tags are shared across the four terminals. The original conversation stays unchanged.")
                    .size(size - 1.0).style(text::secondary),
            ].spacing(10);
            if let Some(error) = editor
                .notice
                .as_deref()
                .or(editor.invalid.as_deref())
                .or_else(|| state.store.error())
            {
                form = form.push(text(error).size(size).style(text::danger));
            }
            form = form.push(
                row![
                    button(
                        text(if editor.saving {
                            "Saving…"
                        } else {
                            "Save details"
                        })
                        .size(size)
                    )
                    .on_press_maybe(
                        writable.then_some(M::AgentSessionsSaveOrganization(reference.clone()))
                    )
                    .style(button::primary),
                    button(text("Cancel").size(size))
                        .on_press_maybe(
                            (!editor.saving)
                                .then_some(M::AgentSessionsCancelOrganization(reference.clone()))
                        )
                        .style(button::secondary),
                ]
                .spacing(8),
            );
            let panel = container(crate::widget_identity_scope::scope(
                reference.epoch.clone(),
                scrollable(form),
            ))
            .padding(22)
            .width(Length::Fixed(
                (self.win_size.width - 32.0).clamp(1.0, 640.0),
            ))
            .max_height((self.win_size.height - 40.0).max(1.0))
            .style(self.popup_style());
            // Consume clicks outside the editor without closing it or touching
            // the terminal behind the session manager.
            let backdrop = mouse_area(
                container(Space::new())
                    .width(Length::Fill)
                    .height(Length::Fill),
            )
            .on_press(M::AgentSessionsOrganize(reference.key));
            return stack![
                Element::from(backdrop),
                Element::from(
                    container(panel)
                        .center_x(Length::Fill)
                        .center_y(Length::Fill)
                )
            ]
            .into();
        }
        let mut heading = row![
            text("Agent Sessions").size(size + 6.0),
            Space::new().width(Length::Fill)
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center);
        if self.config.experimental_task_sidebar {
            let badge = self.task_attention_badge();
            let tasks = button(
                text(match &badge {
                    Some((total, _)) => format!("Tasks · {total}"),
                    None => "Tasks".to_owned(),
                })
                .size(size),
            )
            .on_press(M::AgentSessionsShowTasks)
            .style(button::secondary);
            heading = heading.push(match badge {
                Some((_, summary)) => Element::from(tooltip(
                    tasks,
                    text(summary).size(size - 1.0),
                    tooltip::Position::Bottom,
                )),
                None => tasks.into(),
            });
        }
        heading = heading.push(
            button(
                text(if state.scanner.is_scanning() {
                    "Refreshing…"
                } else {
                    "Refresh"
                })
                .size(size),
            )
            .on_press_maybe((!state.scanner.is_scanning()).then_some(M::AgentSessionsRefresh))
            .style(button::secondary),
        );
        heading = heading.push(
            button(text("Close").size(size))
                .on_press(M::AgentSessionsClose)
                .style(button::text),
        );
        let codex = state.codex_count;
        let claude = state.catalog.sessions.len() - codex;
        let observed = state.observed_count;
        let query = crate::find_focus::picker_input(
            super::AGENT_SESSIONS_INPUT_ID.clone(),
            &state.query,
            text_input(
                "Search names, tags, projects…  provider:codex tag:review -is:live",
                &state.query,
            )
            .on_input(M::AgentSessionsQuery)
            .size(size)
            .padding(9),
            crate::find_focus::PickerKeys::Sessions {
                editing: state.editing(),
            },
        );
        let providers = [
            ("All agents", None),
            ("Codex", Some(SessionProvider::Codex)),
            ("Claude", Some(SessionProvider::Claude)),
        ];
        let mut filters = row![].spacing(5);
        for (label, provider) in providers {
            filters = filters.push(
                button(text(label).size(size))
                    .on_press(M::AgentSessionsProvider(provider))
                    .style(if state.provider == provider {
                        button::primary
                    } else {
                        button::secondary
                    }),
            );
        }
        for archive in SessionArchiveFilter::ALL {
            filters = filters.push(
                button(text(archive.label()).size(size - 1.0))
                    .on_press(M::AgentSessionsArchiveFilter(archive))
                    .style(if state.archive == archive {
                        button::primary
                    } else {
                        button::secondary
                    }),
            );
        }
        let mut statuses = row![].spacing(4);
        for (label, status) in [
            ("All activity", None),
            ("Ready", Some(SessionStatus::Idle)),
            ("Working", Some(SessionStatus::Working)),
            ("Waiting", Some(SessionStatus::Waiting)),
            ("Unknown", Some(SessionStatus::Unknown)),
            ("Provider archived", Some(SessionStatus::Archived)),
        ] {
            statuses = statuses.push(
                button(text(label).size(size - 1.0))
                    .width(Length::Fixed(
                        label.chars().count() as f32 * size * 0.6 + 24.0,
                    ))
                    .on_press(M::AgentSessionsStatus(status))
                    .style(if state.status == status {
                        button::primary
                    } else {
                        button::secondary
                    }),
            );
        }
        let library = state.metadata();
        let matching = state.visible.len();
        let batch_reference = state.batch_reference();
        let mut list = column![].spacing(5);
        let page = state.page_range();
        let start = page.start;
        for session in state.visible_sessions(page) {
            let key = session_key(session);
            let selected = state.selected.as_ref() == Some(&key);
            let here = state
                .bindings
                .get(&open_session_key(session))
                .and_then(|id| self.session_index_by_id(*id))
                .is_some();
            // One identity lookup for every personal fact on this row.
            let facts = library.facts(session.provider, &session.id);
            let title = row![
                text(if facts.pinned {
                    format!("★ {}", session.provider.label())
                } else {
                    session.provider.label().into()
                })
                .size(size - 1.0),
                text(facts.display_title(&session.title)).size(size),
                Space::new().width(Length::Fill),
                text(age(session.updated_at_ms)).size(size - 2.0)
            ]
            .spacing(8);
            let mut content = column![
                title,
                text(session.cwd.to_string_lossy().into_owned()).size(size - 2.0),
                text(if here {
                    "Open in this window".to_owned()
                } else {
                    let pids = state.catalog.live_pids(session);
                    if pids.is_empty() {
                        session.status.label().to_owned()
                    } else {
                        format!("Process observed · {}", session.status.label())
                    }
                })
                .size(size - 2.0)
            ]
            .spacing(3);
            if !facts.tags.is_empty() {
                content = content.push(text(hashtags(facts.tags)).size(size - 2.0));
            }
            if facts.archived {
                content = content.push(text("Archived in library").size(size - 2.0));
            }
            let session_button = button(content)
                .on_press(M::AgentSessionsSelect(key.clone()))
                .width(Length::Fill)
                .padding(9)
                .style(if selected {
                    button::primary
                } else {
                    button::secondary
                });
            let row: Element<'_, M> = if state.bulk_mode {
                let reference = batch_reference.clone();
                let checked_key = key.clone();
                row![
                    checkbox(state.checked.contains(&key)).on_toggle_maybe(
                        (!state.bulk_saving).then_some(move |checked| M::AgentSessionsChecked(
                            reference.clone(),
                            checked_key.clone(),
                            checked
                        ))
                    ),
                    session_button
                ]
                .spacing(8)
                .align_y(iced::Alignment::Center)
                .into()
            } else {
                session_button.into()
            };
            list = list.push(crate::widget_identity_scope::scope_key(
                (key, state.bulk_mode),
                row,
            ));
        }
        if matching == 0 {
            list = list.push(
                text(if state.scanner.is_scanning() {
                    "Looking for your Codex and Claude sessions…"
                } else if state.catalog.sessions.is_empty() {
                    "No saved sessions found. Start a Codex or Claude conversation, then refresh."
                } else {
                    "No sessions match these filters."
                })
                .size(size),
            );
        }
        let end = (start + PAGE_SIZE).min(matching);
        let pages = matching.div_ceil(PAGE_SIZE).max(1);
        let page_controls = row![
            button(text("Previous").size(size - 1.0))
                .on_press_maybe(
                    (state.page > 0).then_some(M::AgentSessionsStep(-(PAGE_SIZE as isize)))
                )
                .style(button::secondary),
            text(format!(
                "{}–{} of {} · page {}/{}",
                if matching == 0 { 0 } else { start + 1 },
                end,
                matching,
                state.page + 1,
                pages
            ))
            .size(size - 1.0),
            button(text("Next").size(size - 1.0))
                .on_press_maybe(
                    (end < matching).then_some(M::AgentSessionsStep(PAGE_SIZE as isize))
                )
                .style(button::secondary),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center);
        let list: Element<'_, M> = column![
            text(format!("{matching} matching · {}", state.sort.label()))
                .size(size - 1.0)
                .style(text::secondary),
            scrollable(list)
                .id(super::AGENT_SESSIONS_LIST_ID.clone())
                .height(Length::Fill),
            page_controls,
        ]
        .spacing(7)
        .height(Length::Fill)
        .into();
        let mut detail = column![].spacing(10);
        let mut actions = column![].spacing(6);
        let mut action_identity = None;
        if let Some(session) = state.selected_session() {
            let facts = library.facts(session.provider, &session.id);
            detail = detail.push(text(facts.display_title(&session.title)).size(size + 2.0));
            if facts.alias.is_some() {
                detail = detail.push(
                    text(format!("Original title: {}", session.title))
                        .size(size - 2.0)
                        .style(text::secondary),
                );
            }
            if !facts.tags.is_empty() {
                detail = detail.push(text(hashtags(facts.tags)).size(size));
            }
            detail = detail.push(
                text(format!(
                    "{}  ·  {}",
                    session.provider.label(),
                    age(session.updated_at_ms)
                ))
                .size(size)
                .style(text::secondary),
            );
            detail = detail.push(text(session.status.label()).size(size));
            let pids = state.catalog.live_pids(session);
            if !pids.is_empty() {
                detail = detail.push(
                    text(format!(
                        "Live process observed · PID {}",
                        pids.iter()
                            .map(u32::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                    .size(size),
                );
            }
            detail = detail.push(text(session.cwd.to_string_lossy().into_owned()).size(size));
            if let Some(branch) = &session.branch {
                detail = detail.push(text(format!("Branch  {branch}")).size(size));
            }
            detail = detail.push(
                text(format!("Session  {}", session.id))
                    .size(size - 1.0)
                    .style(text::secondary),
            );
            // Computed by the background check; never derived here, where it
            // would touch the project directory and history file.
            let command = state.preflight.command(session);
            if let Some(command) = command {
                detail = detail.push(
                    text(format!("Resume command  {command}"))
                        .size(size - 1.0)
                        .style(text::secondary),
                );
            }
            detail = detail.push(text("Recent conversation").size(size));
            detail = detail.push(
                text(if session.preview.is_empty() {
                    "No text preview available".into()
                } else {
                    session.preview.clone()
                })
                .size(size),
            );
            let key = session_key(session);
            let pinned = facts.pinned;
            if let Some(timestamp) = facts.last_resumed_ms {
                detail = detail.push(
                    text(format!("Last resumed {}", age(timestamp)))
                        .size(size - 1.0)
                        .style(text::secondary),
                );
            }
            let bound = self.agent_session_tab(&key).is_some();
            let ready = state.preflight.ready_launch(session).is_some();
            let checking = state.pending_confirm.is_some();
            // Switching to this window's own tab never starts a second CLI.
            let warning = state.resume_warning().filter(|_| !bound);
            if let Some(warning) = warning {
                actions = actions.push(
                    text(format!(
                        "⚠ {} Choose Resume anyway to start another CLI, or press Esc to cancel.",
                        warning.text
                    ))
                    .size(size - 1.0)
                    .style(text::warning),
                );
            }
            if bound {
                actions = actions.push(
                    text("Open in this window")
                        .size(size - 1.0)
                        .style(text::secondary),
                );
            } else {
                let (message, unavailable) = match state.preflight.state() {
                    SessionPreflightState::Idle => ("Select a session to check".to_owned(), false),
                    SessionPreflightState::Checking => {
                        ("Checking project and agent installation…".to_owned(), false)
                    }
                    SessionPreflightState::Ready(_) => ("Ready to resume".to_owned(), false),
                    SessionPreflightState::Unavailable(error) => (error.clone(), true),
                };
                let status = text(message).size(size - 1.0);
                actions = actions.push(if unavailable {
                    status.style(text::danger)
                } else {
                    status.style(text::secondary)
                });
                if unavailable {
                    actions = actions.push(
                        button(text("Check again").size(size - 1.0))
                            .on_press(M::AgentSessionsCheck)
                            .style(button::text),
                    );
                }
            }
            actions = actions.push(
                button(
                    text(if bound {
                        "Switch to open tab"
                    } else if checking {
                        "Checking before opening…"
                    } else if warning.is_some() {
                        "Resume anyway"
                    } else {
                        "Resume in new tab"
                    })
                    .size(size),
                )
                .on_press_maybe(
                    ((bound || ready) && !checking).then(|| M::AgentSessionsResume(key.clone())),
                )
                .padding([8, 14])
                .width(Length::Fill)
                .style(if warning.is_some() {
                    button::danger
                } else {
                    button::primary
                }),
            );
            // Only this window's own pending writes disable organization; the
            // periodic reload of other terminals' changes never does.
            let writable = state.store.is_loaded()
                && !state.store.is_saving()
                && state.store.error().is_none();
            actions = actions.push(
                row![
                    button(
                        text(if pinned {
                            "★ Unpin"
                        } else {
                            "☆ Pin session"
                        })
                        .size(size - 1.0)
                    )
                    .on_press_maybe(writable.then(|| M::AgentSessionsPin(key.clone())))
                    .style(button::secondary),
                    button(text("Copy resume command").size(size - 1.0))
                        .on_press_maybe(
                            command.is_some().then(|| M::AgentSessionsCopy(key.clone())),
                        )
                        .style(button::text),
                ]
                .spacing(8)
                .wrap(),
            );
            let archived = facts.archived;
            // Iced buttons retain a press until release. A refresh may replace
            // the selected conversation or change an action while held, so the
            // complete identity must retire the old subtree's pressed state.
            action_identity = Some((
                key.clone(),
                pinned,
                archived,
                bound,
                ready,
                checking,
                warning.is_some(),
                command.is_some(),
            ));
            actions = actions.push(
                row![
                    button(text("Name and tags…").size(size - 1.0))
                        .on_press_maybe(writable.then_some(M::AgentSessionsOrganize(key.clone())))
                        .style(button::secondary),
                    button(
                        text(if archived {
                            "Restore to library"
                        } else {
                            "Archive in library"
                        })
                        .size(size - 1.0)
                    )
                    .on_press_maybe(writable.then_some(M::AgentSessionsArchive(key)))
                    .style(button::text),
                ]
                .spacing(8)
                .wrap(),
            );
        } else if state.selection_hidden() {
            // A refresh or filter removed the chosen conversation. It is never
            // replaced by whichever row moved into its place. When the user's
            // own change moved it, say so and which view finds it.
            detail = detail.push(
                text(state.left_view.unwrap_or(
                    "The selected conversation is no longer listed here. Its actions are paused until you select a conversation.",
                ))
                .size(size)
                .style(text::warning),
            );
        } else {
            detail = detail.push(text("Select a conversation to preview and resume.").size(size));
        }
        if let Some(notice) = &state.notice {
            let duplicate = matches!(state.preflight.state(), SessionPreflightState::Unavailable(error) if error == notice);
            if !duplicate {
                actions = actions.push(text(notice.clone()).size(size - 1.0).style(text::danger));
            }
        }
        if state.bulk_mode {
            actions = column![text(
                "Bulk selection is active. Finish organizing to resume a conversation."
            )
            .size(size - 1.0)
            .style(text::secondary)];
        }
        let actions =
            crate::widget_identity_scope::scope_key((action_identity, state.bulk_mode), actions);
        let details: Element<'_, M> = column![scrollable(detail).height(Length::Fill), actions]
            .spacing(10)
            .height(Length::Fill)
            .into();
        let wide = self.win_size.width >= 780.0;
        // At compact sizes the filter controls and action bar can exceed the
        // available height. Give the results a useful minimum and let the
        // whole manager scroll, keeping every action reachable.
        let compact = !wide || self.win_size.height < 720.0;
        let content_height = if compact {
            Length::Fixed(if wide { 380.0 } else { 540.0 })
        } else {
            Length::Fill
        };
        let content: Element<'_, M> = if wide {
            row![
                container(list)
                    .width(Length::FillPortion(5))
                    .height(Length::Fill),
                container(details)
                    .width(Length::FillPortion(4))
                    .height(Length::Fill)
                    .padding(8)
            ]
            .spacing(14)
            .height(content_height)
            .into()
        } else {
            column![
                container(list).height(Length::FillPortion(1)),
                container(details).height(Length::FillPortion(1))
            ]
            .spacing(8)
            .height(content_height)
            .into()
        };
        let mut project_controls = column![row![
            button(text(format!("Projects · {}", state.projects.len())).size(size - 1.0))
                .on_press(M::AgentSessionsProjectsToggle)
                .style(if state.show_projects {
                    button::primary
                } else {
                    button::secondary
                }),
            text(
                state
                    .project_selection
                    .as_deref()
                    .map(|path| jterm_core::review_input::safe_inline_display(
                        &path.to_string_lossy(),
                        1024
                    ))
                    .unwrap_or_else(|| "Choose a project to focus its conversations".into())
            )
            .size(size - 2.0)
            .style(text::secondary),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center)
        .wrap()]
        .spacing(6);
        if state.show_projects {
            let mut projects = column![].spacing(4);
            for project in &state.projects {
                projects = projects.push(
                    button(
                        row![
                            text(jterm_core::review_input::safe_inline_display(
                                &project.root.to_string_lossy(),
                                1024
                            ))
                            .size(size - 1.0),
                            Space::new().width(Length::Fill),
                            text(format!(
                                "{} active · {} live · {} waiting · {} pinned · {} archived",
                                project.total,
                                project.live,
                                project.waiting,
                                project.pinned,
                                project.archived
                            ))
                            .size(size - 2.0),
                        ]
                        .spacing(8)
                        .wrap(),
                    )
                    .width(Length::Fill)
                    .padding(7)
                    .on_press(M::AgentSessionsProject(project.root.clone()))
                    .style(
                        if state.project_selection.as_ref() == Some(&project.root) {
                            button::primary
                        } else {
                            button::secondary
                        },
                    ),
                );
            }
            project_controls =
                project_controls.push(scrollable(projects).height(Length::Fixed(124.0)));
        }
        let search_problem = state
            .query_notice
            .as_deref()
            .or(state.query_error.as_deref());
        let search_help = text(search_problem.unwrap_or(
            "Search: tag:review provider:codex project:\"my project\" is:pinned -is:live",
        ))
        .size(size - 2.0);
        let search_help = if search_problem.is_some() {
            search_help.style(text::danger)
        } else {
            search_help.style(text::secondary)
        };
        let heading: Element<'_, M> = if self.win_size.width < 600.0 {
            heading.wrap().into()
        } else {
            heading.into()
        };
        let bulk_controls: Element<'_, M> = if state.bulk_mode {
            let checked_keys: HashSet<_> = state
                .checked
                .iter()
                .map(|(provider, id)| (*provider, id.as_str()))
                .collect();
            let visible_selected = state
                .visible_sessions(0..matching)
                .filter(|session| checked_keys.contains(&(session.provider, session.id.as_str())))
                .count();
            let hidden = state.checked.len().saturating_sub(visible_selected);
            let writable = state.store.is_loaded()
                && !state.store.is_saving()
                && !state.bulk_saving
                && !state.checked.is_empty();
            // One projection of the page serves both the widget identity and
            // the frozen reference its "Select visible page" action carries.
            let page_keys = state.page_keys();
            let page_reference = state.page_reference_for(page_keys.clone());
            let mut controls = column![
                row![
                    text(format!(
                        "{} selected · {} hidden by filters",
                        state.checked.len(),
                        hidden
                    ))
                    .size(size),
                    button(text("Finish organizing").size(size - 1.0))
                        .style(button::secondary)
                        .on_press_maybe((!state.bulk_saving).then_some(M::AgentSessionsBulkToggle)),
                ]
                .spacing(8)
                .wrap(),
                crate::widget_identity_scope::scope(
                    state.bulk_epoch.clone(),
                    crate::widget_identity_scope::scope_key(
                        page_keys,
                        row![
                            button(text("Select visible page").size(size - 1.0))
                                .style(button::secondary)
                                .on_press_maybe(
                                    (!state.bulk_saving)
                                        .then_some(M::AgentSessionsSelectVisible(page_reference))
                                ),
                            button(text("Clear selection").size(size - 1.0))
                                .style(button::text)
                                .on_press_maybe((!state.bulk_saving).then(|| {
                                    M::AgentSessionsClearChecked(batch_reference.clone())
                                })),
                        ]
                        .spacing(8)
                        .wrap()
                    )
                ),
            ]
            .spacing(6);
            let mut actions = row![].spacing(6);
            for (label, action) in [
                ("Pin", SessionBatchAction::Pin(true)),
                ("Unpin", SessionBatchAction::Pin(false)),
                ("Archive", SessionBatchAction::Archive(true)),
                ("Restore", SessionBatchAction::Archive(false)),
            ] {
                actions = actions.push(
                    button(text(label).size(size - 1.0))
                        .style(button::secondary)
                        .on_press_maybe(
                            writable
                                .then(|| M::AgentSessionsBatch(batch_reference.clone(), action)),
                        ),
                );
            }
            let reference = batch_reference.clone();
            let tag_problem = batch_tag_problem(&state.bulk_tag);
            controls = controls.push(
                text_input("One tag to add or remove", &state.bulk_tag)
                    .size(size)
                    .on_input_maybe((!state.bulk_saving).then_some({
                        move |value| M::AgentSessionsBulkTag(reference.clone(), value)
                    })),
            );
            if let Some(problem) = &tag_problem {
                controls =
                    controls.push(text(problem.clone()).size(size - 1.0).style(text::danger));
            }
            for (label, action) in [
                (
                    "Add tag",
                    SessionBatchAction::AddTag(state.bulk_tag.clone()),
                ),
                (
                    "Remove tag",
                    SessionBatchAction::RemoveTag(state.bulk_tag.clone()),
                ),
            ] {
                actions = actions.push(
                    button(text(label).size(size - 1.0))
                        .style(button::secondary)
                        .on_press_maybe(
                            (writable
                                && !state.bulk_tag.trim().is_empty()
                                && tag_problem.is_none())
                            .then(|| M::AgentSessionsBatch(batch_reference.clone(), action)),
                        ),
                );
            }
            controls = controls.push(crate::widget_identity_scope::scope(
                state.bulk_epoch.clone(),
                crate::widget_identity_scope::scope_key(state.bulk_tag.clone(), actions.wrap()),
            ));
            if let Some(notice) = &state.bulk_notice {
                controls = controls.push(text(notice).size(size - 1.0));
            }
            controls = controls.push(text("Actions apply to the complete checked selection, including hidden conversations. Provider transcripts stay intact.")
                .size(size - 2.0).style(text::secondary));
            container(controls)
                .padding(8)
                .style(container::bordered_box)
                .into()
        } else {
            button(
                text(if state.checked.is_empty() {
                    "Bulk organize…".to_owned()
                } else {
                    format!("Bulk organize… ({} checked)", state.checked.len())
                })
                .size(size - 1.0),
            )
            .on_press(M::AgentSessionsBulkToggle)
            .style(button::secondary)
            .into()
        };
        let mut body = column![heading,
            text(format!("{} conversations   ·   {codex} Codex   ·   {claude} Claude   ·   {observed} observed live", state.catalog.sessions.len())).size(size).style(text::secondary),
            query, search_help, filters.wrap(), statuses.wrap(),
            row![
                checkbox(state.live_only).label("Observed live only").on_toggle(M::AgentSessionsLive).size(size),
                checkbox(state.project_only).label("This folder")
                    .on_toggle_maybe(state.project.as_ref().map(|_| M::AgentSessionsScope as fn(bool) -> M)).size(size),
                tooltip(
                    button(text(format!("Sort: {} ↻", state.sort.label())).size(size))
                        .on_press(M::AgentSessionsSort(state.next_sort())).style(button::secondary),
                    text(format!(
                        "Cycle {} · Ctrl+S",
                        SessionSort::ALL.map(SessionSort::label).join(" / ")
                    ))
                    .size(size - 1.0),
                    tooltip::Position::Bottom,
                ),
                button(text("Clear filters").size(size - 1.0)).on_press(M::AgentSessionsClear).style(button::text),
            ].spacing(12).align_y(iced::Alignment::Center).wrap(),
            row![
                checkbox(state.pinned_only).label("Pinned only").on_toggle(M::AgentSessionsPinned).size(size),
                checkbox(state.recent_only).label("Previously resumed").on_toggle(M::AgentSessionsRecent).size(size),
                text(if !state.store.is_loaded() { "Loading saved library…" } else if state.store.is_saving() { "Saving library…" } else { "Names, tags, pins and archive are shared across terminals" }).size(size - 2.0).style(text::secondary),
            ].spacing(12).align_y(iced::Alignment::Center).wrap(),
            project_controls,
            bulk_controls,
            text("Activity reflects the last saved event. Live badges require an observed matching process.").size(size - 2.0).style(text::secondary),
            content,
        ].spacing(9);
        if state.project_only {
            if let Some(project) = &state.project {
                body = body.push(
                    text(format!(
                        "Folder scope: {} (including subfolders)",
                        project.display()
                    ))
                    .size(size - 2.0)
                    .style(text::secondary),
                );
            }
        }
        if let Some(error) = state.store.error() {
            body = body.push(
                text(format!("Saved library: {error}"))
                    .size(size - 2.0)
                    .style(text::danger),
            );
        }
        for warning in state.catalog.warnings.iter().take(2) {
            body = body.push(text(warning.clone()).size(size - 2.0).style(text::warning));
        }
        body = body.push(
            text(if state.bulk_mode { "Bulk mode · checked conversations stay selected across filters · Esc finishes organizing" } else { "↑ ↓ select · PgUp/PgDn page · Home/End list edges · Ctrl+L search · Ctrl+S sort · Enter resume · F5 refresh · Esc close" })
                .size(size - 2.0)
                .style(text::secondary),
        );
        let body: Element<'_, M> = if compact {
            scrollable(body).height(Length::Fill).into()
        } else {
            body.into()
        };
        let panel = container(body)
            .padding(18)
            .width(Length::Fixed(
                (self.win_size.width - 32.0).clamp(1.0, 1120.0),
            ))
            .height(Length::Fixed((self.win_size.height - 40.0).max(1.0)))
            .style(self.popup_style());
        let dismiss = mouse_area(
            container(Space::new())
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .on_press(M::AgentSessionsClose);
        let centered = container(mouse_area(panel).on_press(M::AgentSessionsSurface))
            .center_x(Length::Fill)
            .center_y(Length::Fill);
        stack![Element::from(dismiss), Element::from(centered)].into()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn workspace_click_rejects_replaced_source_and_hidden_rows() {
        let first = session(SessionProvider::Codex, "exact-id", "First source");
        let mut state = library();
        state.replace_catalog(catalog(vec![first.clone()]));
        let reference = WorkspaceSessionRef {
            epoch: state.catalog_epoch,
            session: first.clone(),
        };
        assert!(state.workspace_reference_current(&reference));
        state.set_query("no matching conversation".into());
        assert!(!state.workspace_reference_current(&reference));
        state.set_query(String::new());
        let mut replacement = first;
        replacement.source = PathBuf::from("/another/profile/session.jsonl");
        state.replace_catalog(catalog(vec![replacement]));
        assert!(!state.workspace_reference_current(&reference));
    }

    #[test]
    fn codex_sidebar_filters_the_catalog_and_history_without_arming_resume() {
        use jterm_core::agent_workspace::{RuntimeState, WorkspaceQuery};
        let mut state = library();
        let mut other_project = session(SessionProvider::Codex, "outside", "Renderer");
        other_project.cwd = "/tmp/projects".into();
        state.replace_catalog(SessionCatalog {
            sessions: vec![
                session(SessionProvider::Codex, "shared", "Renderer"),
                session(SessionProvider::Claude, "shared", "Renderer"),
                session(SessionProvider::Codex, "idle", "Renderer"),
                other_project,
            ],
            live_processes: vec![
                live(SessionProvider::Codex, "shared", 1),
                live(SessionProvider::Claude, "shared", 2),
                live(SessionProvider::Codex, "outside", 3),
            ],
            ..Default::default()
        });
        state.project_selection = Some("/tmp/project".into());
        state.set_query("Renderer".into());
        state.set_provider(Some(SessionProvider::Claude));
        state.set_workspace_activity(WorkspaceActivity::Running);
        state.pending_confirm = state.selected.clone();
        state.workspace_pending = true;
        state.show_projects = true;
        assert_eq!(state.workspace_visible(), [1]);
        state.set_codex_cli_only(true);
        state.set_codex_cli_only(true); // Reusing the palette command must not toggle off.
        assert_eq!(state.workspace_visible(), [0]);
        assert!(state.pending_confirm.is_none() && !state.workspace_pending);
        assert!(!state.show_projects);
        let history = WorkspaceQuery::parse(state.tools.query()).unwrap();
        let (indexed, _) = workspace_catalog(1);
        let mut row = indexed.workspace.rows.into_values().next().unwrap();
        row.title = "Renderer".into();
        row.runtime = RuntimeState::Attached;
        assert!(history.matches(&row));
        for kind in [ConversationKind::Api, ConversationKind::Task] {
            row.kind = kind;
            assert!(!history.matches(&row));
        }
        row.kind = ConversationKind::Cli;
        row.provider = "Codex proxy".into();
        assert!(!history.matches(&row));
        state.set_workspace_activity(WorkspaceActivity::All);
        assert_eq!(state.workspace_visible(), [0, 2]);
        state.set_codex_cli_only(false);
        assert_eq!(state.workspace_visible(), [1]);
        assert!(!state.live_only);
        assert_eq!(state.query, "Renderer");
        assert_eq!(state.project_selection, Some("/tmp/project".into()));
    }

    #[test]
    fn codex_sidebar_fast_path_agrees_with_qualified_workspace_search() {
        let (mut state, index) = workspace_catalog(4);
        for (i, session) in state.catalog.sessions.iter().enumerate() {
            let row = state
                .workspace
                .rows
                .get_mut(index.identity(session).unwrap())
                .unwrap();
            match i {
                0 => row.kind = ConversationKind::Task,
                1 => row.provider = "Other Codex".into(),
                2 => row.provider = "coDEX".into(),
                _ => row.pinned = true,
            }
        }
        state.set_codex_cli_only(true);
        let visible = |state: &SessionLibrary| {
            state.workspace_visible_by(|session| state.workspace.rows.get(index.identity(session)?))
        };
        assert_eq!(visible(&state), [3, 2]);
        state.pinned_only = true;
        assert_eq!(visible(&state), [3]);
        state.pinned_only = false;
        state.set_query("title:provider".into());
        assert_eq!(visible(&state), [3, 2]);
        state.set_query("-provider:codex".into());
        assert!(visible(&state).is_empty());
    }

    #[test]
    fn codex_sidebar_yields_to_manual_type_provider_and_reset() {
        let mut state = library();
        state.set_workspace_scope(ConversationScope::Api);
        state.set_codex_cli_only(true);
        state.set_codex_cli_only(false);
        assert_eq!(state.scope, ConversationScope::Api);
        state.set_codex_cli_only(true);
        state.set_workspace_scope(ConversationScope::Task);
        assert!(state.before_codex.is_none() && state.provider.is_none());
        assert_eq!(state.scope, ConversationScope::Task);
        state.set_codex_cli_only(true);
        state.set_provider(Some(SessionProvider::Claude));
        assert!(state.before_codex.is_none());
        assert_eq!(state.provider, Some(SessionProvider::Claude));
        state.set_codex_cli_only(true);
        state.clear_filters();
        state.set_codex_cli_only(false);
        assert!(!state.has_workspace_filters());
        assert!(state.tools.query().is_empty());
    }

    #[test]
    fn workspace_scope_applies_to_history_and_withdraws_hidden_cli_actions() {
        let first = session(SessionProvider::Codex, "exact-id", "Renderer");
        let mut state = library();
        state.replace_catalog(catalog(vec![first.clone()]));
        let reference = WorkspaceSessionRef {
            epoch: state.catalog_epoch,
            session: first,
        };
        assert!(state.workspace_reference_current(&reference));
        state.scope = ConversationScope::Api;
        state.query = "Renderer".into();
        assert!(!state.workspace_reference_current(&reference));
        assert!(state.workspace_search_query().contains(" kind:api"));
        state.archive = SessionArchiveFilter::Archived;
        state.pinned_only = true;
        let search = state.workspace_search_query();
        assert!(search.contains(" is:archived") && search.contains(" is:pinned"));
        state.clear_filters();
        assert!(state.workspace_search_query().is_empty());
        assert_eq!(state.scope, ConversationScope::All);
    }

    fn local_task_fixture(count: usize) -> TaskManager {
        use jterm_core::agent_task::{AgentProvider, NewTask};
        let mut manager = TaskManager::new();
        for index in 0..count {
            manager
                .create(NewTask {
                    title: format!("Task {index}"),
                    provider: AgentProvider::Codex,
                    repo_root: "/project".into(),
                    worktree_path: format!("/worktrees/{index}").into(),
                    branch: format!("task/{index}"),
                    base_commit: "a".repeat(40),
                    source_context: None,
                })
                .unwrap();
        }
        manager
    }

    #[test]
    fn workspace_task_lookup_checks_the_source_even_with_missing_or_stale_hints() {
        let manager = local_task_fixture(4);
        let runtime = AgentRuntimeManager::new();
        let tasks = WorkspaceTasks {
            manager: &manager,
            runtime: &runtime,
            namespace: "test:/one".into(),
        };
        let rows = tasks.rows();
        assert_eq!(rows.len(), 4);
        assert_eq!(tasks.projections(), tasks.index_rows());
        for (id, row) in &rows {
            assert_eq!(tasks.by_id(*id).as_ref(), Some(row));
            for hint in [None, Some(rows[0].0), Some(*id), Some(TaskId::new())] {
                assert_eq!(tasks.for_conversation(&row.id, hint), Some(*id));
            }
            let foreign =
                jterm_core::agent_workspace::task_id("test:/two", &id.to_string()).unwrap();
            assert!(tasks.for_conversation(&foreign, Some(*id)).is_none());
            assert!(tasks
                .for_conversation(&ConversationId(id.to_string()), Some(*id))
                .is_none());
        }
        assert!(tasks.by_id(TaskId::new()).is_none());
        let invalid = WorkspaceTasks {
            namespace: String::new(),
            ..tasks
        };
        assert!(invalid.index_rows().is_empty());
        assert!(invalid
            .for_conversation(&rows[0].1.id, Some(rows[0].0))
            .is_none());
    }

    #[test]
    #[ignore = "local task lookup timings, run with --ignored --nocapture"]
    fn workspace_task_single_lookup_timing() {
        fn median<T>(mut sample: impl FnMut() -> T) -> Duration {
            let mut times = [Duration::ZERO; 7];
            for time in &mut times {
                let start = Instant::now();
                std::hint::black_box(sample());
                *time = start.elapsed();
            }
            times.sort_unstable();
            times[times.len() / 2]
        }
        let manager = local_task_fixture(4096);
        let runtime = AgentRuntimeManager::new();
        let tasks = WorkspaceTasks {
            manager: &manager,
            runtime: &runtime,
            namespace: "test:/bench".into(),
        };
        let last = manager.tasks().last().unwrap().id;
        let old = || {
            tasks
                .rows()
                .into_iter()
                .find(|(id, _)| *id == last)
                .map(|(_, row)| row)
        };
        let target = tasks.by_id(last).unwrap();
        assert_eq!(old().as_ref(), Some(&target));
        assert_eq!(tasks.for_conversation(&target.id, Some(last)), Some(last));
        let full = median(old);
        let single = median(|| tasks.by_id(last));
        let evidence = median(|| tasks.for_conversation(&target.id, Some(last)));
        eprintln!(
            "4096 local tasks, last ID, median of 7: full {full:?}, single {single:?}, evidence with hint {evidence:?}"
        );
    }

    #[test]
    fn workspace_live_binding_includes_provider_source() {
        let first = session(SessionProvider::Codex, "same-native-id", "First source");
        let mut second = first.clone();
        second.source = PathBuf::from("/another/profile/session.jsonl");
        assert_ne!(open_session_key(&first), open_session_key(&second));
        assert!(!same_launch_target(&first, &second));
    }

    use super::*;
    use std::time::Instant;
    fn session(provider: SessionProvider, id: &str, title: &str) -> AgentSession {
        AgentSession {
            provider,
            id: id.into(),
            title: title.into(),
            cwd: "/tmp/project".into(),
            updated_at_ms: 0,
            status: SessionStatus::Idle,
            preview: "recent message".into(),
            branch: Some("main".into()),
            source: "/tmp/session.jsonl".into(),
            archived: false,
        }
    }
    fn catalog(sessions: Vec<AgentSession>) -> SessionCatalog {
        SessionCatalog {
            sessions,
            ..Default::default()
        }
    }

    // Build the worker's real source-qualified index without starting a daemon.
    fn workspace_catalog(
        count: usize,
    ) -> (
        SessionLibrary,
        jterm_core::agent_workspace::WorkspaceCliCatalogIndex,
    ) {
        let mut state = library();
        state.catalog.sessions = (0..count)
            .map(|n| {
                let mut item = session(
                    SessionProvider::Codex,
                    &format!("native-{}", n.max(1)),
                    "Provider title",
                );
                // Two profiles share a native ID. Only the homes need to exist.
                let home = if n == 0 { "/" } else { "/tmp" };
                item.source = PathBuf::from(home).join(format!("sessions/{n}.jsonl"));
                item.updated_at_ms = (count - n) as u64;
                item
            })
            .collect();
        let (index, rows) = jterm_core::agent_workspace::WorkspaceCliCatalogIndex::prepare(
            &state.catalog,
            &SessionLibrarySnapshot::default(),
        );
        state.workspace.rows = rows.into_iter().map(|row| (row.id.clone(), row)).collect();
        assert_eq!(state.workspace.rows.len(), count);
        (state, index)
    }

    #[test]
    fn desktop_snapshot_retires_closed_and_exited_panes_only() {
        let (mut state, _) = workspace_catalog(2);
        let first = open_session_key(&state.catalog.sessions[0]);
        let second = open_session_key(&state.catalog.sessions[1]);
        state.bindings.insert(first.clone(), 11);
        state.bindings.insert(second.clone(), 22);
        let both = state.desktop_snapshot([(22, false), (11, false)].into_iter());
        assert_eq!(both.len(), 2);
        assert_ne!(both[0].0.session_id, both[1].0.session_id);
        assert_eq!((both[0].1, both[1].1), (1, 0));

        // A closes while B's provider is absent from one scan.
        let missing = state.catalog.sessions.pop().unwrap();
        let panes = [(33, false), (22, false)];
        assert!(state.desktop_snapshot(panes.into_iter()).is_empty());
        assert!(!state.bindings.contains_key(&first));
        assert_eq!(state.bindings[&second], 22);
        state.catalog.sessions.push(missing);
        let restored = state.desktop_snapshot(panes.into_iter());
        assert_eq!(restored, [(both[1].0.clone(), 1, 22)]);

        let held = [(33, false), (22, true)];
        assert!(state.desktop_snapshot(held.into_iter()).is_empty());
        assert!(state.bindings.is_empty());
        state.bindings.insert(second, 44);
        let reopened = state.desktop_snapshot([(44, false)].into_iter());
        assert_eq!(reopened[0].0.session_id, both[1].0.session_id);
        assert_eq!(reopened[0].0.pane_id, "44");
    }

    #[test]
    fn shared_actions_never_substitute_a_different_profile() {
        let (mut state, _) = workspace_catalog(2);
        let first = state.catalog.sessions[0].clone();
        let second = state.catalog.sessions[1].clone();
        let other = session(SessionProvider::Claude, "other", "Other");
        let key = session_key(&second);
        state.selected = Some(key.clone());
        state.workspace_source = Some(open_session_key(&other));
        assert!(state.shared_target(&key).is_err());
        state.workspace_source = Some(open_session_key(&second));
        assert_eq!(state.shared_target(&key).unwrap(), second);

        state.replace_catalog(SessionCatalog {
            sessions: vec![second.clone(), other.clone()],
            ..Default::default()
        });
        state.query = "unmatched-unique-selection".into();
        assert!(state.shared_target(&key).is_err());
        state.query.clear();
        assert_eq!(state.shared_target(&key).unwrap(), second);

        state.replace_catalog(SessionCatalog {
            sessions: vec![first, other.clone()],
            ..Default::default()
        });
        assert!(state.shared_target(&key).is_err());
        state.selected = Some(session_key(&other));
        assert_eq!(state.shared_target(&session_key(&other)).unwrap(), other);
        assert!(state.shared_target(&key).is_err());
        let error = state
            .shared_batch(&[session_key(&other), key], &SessionBatchAction::Pin(true))
            .unwrap_err();
        assert!(error.contains("exact source"));
    }

    #[test]
    fn workspace_single_lookup_matches_sidebar_order_and_skips_unrelated_rows() {
        let (mut state, index) = workspace_catalog(12);
        state.catalog.sessions.reverse();
        let eligible = |s: &AgentSession| s.id == "native-1";
        let resolved = std::cell::Cell::new(0);
        let matches = state
            .workspace_candidates(
                |s| {
                    assert!(eligible(s));
                    resolved.set(resolved.get() + 1);
                    index
                        .identity(s)
                        .and_then(|id| state.workspace.rows.get(id))
                },
                eligible,
            )
            .unwrap()
            .count();
        assert_eq!((matches, resolved.get()), (2, 2));
        for query in ["", "Provider", "unmatched"] {
            state.query = query.into();
            let visible = state.workspace_visible();
            let expected = visible
                .iter()
                .map(|&i| &state.catalog.sessions[i])
                .find(|s| eligible(s));
            assert_eq!(state.workspace_find(eligible), expected);
        }
    }

    #[test]
    fn workspace_projection_process_visibility_is_provider_scoped() {
        let target = session(SessionProvider::Claude, "same-id", "Running");
        let mut state = library();
        state.replace_catalog(SessionCatalog {
            sessions: vec![
                session(SessionProvider::Codex, "same-id", "Other provider"),
                session(SessionProvider::Claude, "other-id", "Other conversation"),
                target.clone(),
            ],
            live_processes: vec![
                live(SessionProvider::Claude, "same-id", 1),
                live(SessionProvider::Claude, "same-id", 2),
            ],
            ..Default::default()
        });
        let keys = live_session_keys(&state.catalog);
        assert_eq!(keys.len(), 1);
        for session in &state.catalog.sessions {
            assert_eq!(
                keys.contains(&(session.provider, session.id.as_str())),
                !state.catalog.live_pids(session).is_empty()
            );
        }
        assert_eq!(state.observed_count, 1);
        state.selected = Some(session_key(&target));
        state.workspace_source = Some(open_session_key(&target));
        assert_eq!(state.selected_session(), Some(&target));
        state.live_only = true;
        assert_eq!(state.workspace_visible(), [2]);
    }

    #[test]
    fn workspace_projection_preserves_sources_order_and_unindexed_fallback() {
        use jterm_core::agent_workspace::{RuntimeState, WorkspaceAttention};
        let (mut state, index) = workspace_catalog(5);
        let id = |n: usize| index.identity(&state.catalog.sessions[n]).unwrap();
        let second = state.workspace.rows.get_mut(id(1)).unwrap();
        second.title = "Shared alias".into();
        second.tags.push("review".into());
        second.pinned = true;
        second.runtime = RuntimeState::Attached;
        second.facts.attention = Some(WorkspaceAttention::Approval);
        state.workspace.rows.get_mut(id(2)).unwrap().archived = true;
        state.workspace.rows.remove(id(3));
        state.catalog.sessions[3].title = "Local fallback".into();
        state.catalog.sessions[4].updated_at_ms = state.catalog.sessions[0].updated_at_ms;
        state.catalog.live_processes = vec![
            live(SessionProvider::Codex, "native-1", 10),
            live(SessionProvider::Codex, "native-3", 11),
        ];

        let visible = |state: &SessionLibrary| {
            state.workspace_visible_by(|session| state.workspace.rows.get(index.identity(session)?))
        };
        // Pins first, then catalog time (stable on ties), even if shared timestamps differ.
        assert_eq!(visible(&state), [1, 0, 4, 3]);
        state.query = "   ".into();
        assert_eq!(visible(&state), [1, 0, 4, 3]);
        state.query = "fallback".into();
        assert_eq!(visible(&state), [3]);
        state.query = "is:archived".into();
        assert_eq!(visible(&state), [2]);
        state.query = "runtime:invalid".into();
        assert!(visible(&state).is_empty());
        state.query.clear();
        state.live_only = true;
        // A provider-only process observation must not override an indexed idle source.
        assert_eq!(visible(&state), [1, 3]);
        state.query = "title:alias tag:review -is:archived".into();
        state.scope = ConversationScope::Cli;
        state.provider = Some(SessionProvider::Codex);
        state.project_selection = Some("/tmp/project".into());
        state.pinned_only = true;
        state.status = Some(SessionStatus::Waiting);
        assert_eq!(visible(&state), [1]);
        state.query = "tag:other".into();
        assert!(visible(&state).is_empty());
    }

    #[test]
    #[ignore = "manual timing of an unfiltered 2,048-session sidebar"]
    fn workspace_projection_timing() {
        let (mut state, index) = workspace_catalog(2048);
        for (n, session) in state.catalog.sessions.iter().enumerate() {
            state
                .workspace
                .rows
                .get_mut(index.identity(session).unwrap())
                .unwrap()
                .pinned = n % 7 == 0;
        }
        let row_for = |session: &AgentSession| state.workspace.rows.get(index.identity(session)?);
        // Original unfiltered path: clone and sort all shared rows, collect IDs,
        // then sort catalog indices with a pair of source lookups per comparison.
        let before = || {
            let matching: HashSet<_> = state
                .workspace_filter()
                .project(&state.workspace.rows.values().cloned().collect::<Vec<_>>())
                .into_iter()
                .map(|row| row.id)
                .collect();
            let sessions = &state.catalog.sessions;
            let mut rows: Vec<_> = (0..sessions.len())
                .filter(|&i| matching.contains(&row_for(&sessions[i]).unwrap().id))
                .collect();
            rows.sort_by_key(|&i| {
                (
                    !row_for(&sessions[i]).unwrap().pinned,
                    std::cmp::Reverse(sessions[i].updated_at_ms),
                )
            });
            rows
        };
        let after = || state.workspace_visible_by(row_for);
        assert_eq!(before(), after());
        let measure = |project: &dyn Fn() -> Vec<usize>| {
            let start = Instant::now();
            for _ in 0..20 {
                std::hint::black_box(project());
            }
            start.elapsed() / 20
        };
        eprintln!(
            "CLI projection per build, original {:?}, borrowed {:?}",
            measure(&before),
            measure(&after)
        );

        let target = &state.catalog.sessions[2047];
        let candidate = |s: &AgentSession| same_launch_target(s, target);
        let full_lookup = || {
            state
                .workspace_visible_by(row_for)
                .into_iter()
                .find(|&i| candidate(&state.catalog.sessions[i]))
        };
        let single_lookup = || {
            state
                .workspace_candidates(row_for, candidate)?
                .min_by_key(|item| state.workspace_order(item))
                .map(|(i, _)| i)
        };
        assert_eq!(full_lookup(), Some(2047));
        assert_eq!(single_lookup(), full_lookup());
        let lookup_time = |lookup: &dyn Fn() -> Option<usize>| {
            let start = Instant::now();
            for _ in 0..50 {
                std::hint::black_box(lookup());
            }
            start.elapsed() / 50
        };
        eprintln!(
            "CLI reference check, full sidebar {:?}, single target {:?}",
            lookup_time(&full_lookup),
            lookup_time(&single_lookup),
        );

        // Deletion eligibility for idle shared rows, including index construction.
        let catalog = &mut state.catalog;
        catalog.live_processes = (1..=512)
            .map(|pid| live(SessionProvider::Codex, &format!("native-{pid}"), pid))
            .collect();
        let scanned = || {
            (0..catalog.sessions.len())
                .filter(|&i| catalog.live_pids(&catalog.sessions[i]).is_empty())
                .collect::<Vec<_>>()
        };
        let indexed = || {
            let live = live_session_keys(catalog);
            (0..catalog.sessions.len())
                .filter(|&i| {
                    let session = &catalog.sessions[i];
                    !live.contains(&(session.provider, session.id.as_str()))
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(scanned(), indexed());
        eprintln!(
            "CLI process checks per build (512 processes), scanned {:?}, indexed {:?}",
            measure(&scanned),
            measure(&indexed)
        );
    }

    #[test]
    fn historical_waiting_is_readable_without_becoming_current_attention() {
        let mut recorded = session(SessionProvider::Codex, "old-waiting", "Saved approval");
        recorded.status = SessionStatus::Waiting;
        let mut state = library();
        state.replace_catalog(catalog(vec![recorded]));
        assert_eq!(state.workspace_visible().len(), 1);
        state.status = Some(SessionStatus::Waiting);
        state.apply_filters();
        assert!(state.workspace_visible().is_empty());
    }
    fn library() -> SessionLibrary {
        SessionLibrary::with_store(SessionLibraryStore::with_path(
            std::env::temp_dir()
                .join(format!(
                    "frost-session-library-test-{}",
                    uuid::Uuid::new_v4()
                ))
                .join("library.json"),
        ))
    }
    fn batch_library() -> SessionLibrary {
        let mut library = library();
        library.replace_catalog(catalog(vec![
            session(
                SessionProvider::Codex,
                "11111111-1111-4111-8111-111111111111",
                "First task",
            ),
            session(
                SessionProvider::Claude,
                "22222222-2222-4222-8222-222222222222",
                "Second task",
            ),
        ]));
        library.open = true;
        library.toggle_bulk();
        settle_library(&mut library);
        library
    }
    fn settle_library(library: &mut SessionLibrary) {
        let until = Instant::now() + Duration::from_secs(3);
        while !library.store.is_loaded() || library.store.is_busy() || library.bulk_saving {
            library.poll();
            assert!(Instant::now() < until, "library worker did not settle");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn bulk_checked_identities_survive_filters_and_archive_exactly_that_selection() {
        let mut library = batch_library();
        library.select_visible(&library.page_reference());
        let selected = library.checked.clone();
        library.query = "Second".into();
        library.reconcile();
        assert_eq!(library.filtered().len(), 1);
        assert_eq!(library.checked, selected);
        let reference = library.batch_reference();
        library.apply_batch(&reference, SessionBatchAction::Archive(true));
        assert!(library.bulk_saving);
        library.clear_checked(&library.batch_reference());
        assert_eq!(
            library.checked, selected,
            "saving cannot relabel its selection"
        );
        settle_library(&mut library);
        for (provider, id) in &selected {
            assert!(library.store.snapshot().is_archived(*provider, id));
        }
        assert_eq!(library.checked, selected);
        assert!(library.filtered().is_empty());
    }

    #[test]
    fn retained_batch_callback_cannot_apply_after_selection_or_opening_changes() {
        let mut library = batch_library();
        let keys = library.page_keys();
        library.check_session(&library.batch_reference(), keys[0].clone(), true);
        let old = library.batch_reference();
        library.check_session(&library.batch_reference(), keys[1].clone(), true);
        library.apply_batch(&old, SessionBatchAction::Pin(true));
        assert!(!library.store.is_busy());
        let old = library.batch_reference();
        library.close();
        library.open = true;
        library.toggle_bulk();
        library.apply_batch(&old, SessionBatchAction::Pin(true));
        assert!(!library.store.is_busy());
        assert_eq!(library.store.snapshot().pinned_count(), 0);
        assert_eq!(library.checked.len(), 2);
    }

    #[test]
    fn batch_tag_is_checked_live_with_the_shared_batch_rules() {
        assert_eq!(batch_tag_problem(""), None);
        assert_eq!(batch_tag_problem("   "), None);
        assert_eq!(batch_tag_problem(" Review "), None);
        assert_eq!(
            batch_tag_problem("review,release").as_deref(),
            Some("A batch adds or removes one tag; remove the comma.")
        );
        assert!(batch_tag_problem(&"t".repeat(SESSION_TAG_MAX_BYTES + 1)).is_some());
        assert!(batch_tag_problem("bad\u{202e}tag").is_some());
        let at_limit = "t".repeat(SESSION_TAG_MAX_BYTES);
        assert_eq!(batch_tag_problem(&at_limit), None);
    }

    #[test]
    fn rejected_batch_keeps_selection_and_tag_draft_and_cannot_use_an_old_tag() {
        let mut library = batch_library();
        library.select_visible(&library.page_reference());
        library.edit_bulk_tag(&library.batch_reference(), "old".into());
        let reference = library.batch_reference();
        library.edit_bulk_tag(&reference, "new".into());
        library.apply_batch(&reference, SessionBatchAction::AddTag("old".into()));
        assert!(!library.store.is_busy());
        library.edit_bulk_tag(&library.batch_reference(), "bad,tag".into());
        library.apply_batch(
            &library.batch_reference(),
            SessionBatchAction::AddTag("bad,tag".into()),
        );
        assert!(!library.store.is_busy());
        assert_eq!(library.checked.len(), 2);
        assert_eq!(library.bulk_tag, "bad,tag");
        assert!(library.bulk_notice.is_some());
        assert!(
            library.editing(),
            "bulk tag input must own Enter rather than resume"
        );
        library.cancel_current_organization();
        assert!(!library.editing());
        assert_eq!(library.bulk_tag, "bad,tag");
    }

    #[test]
    fn select_visible_page_is_atomic_at_the_batch_limit_and_rejects_a_changed_page() {
        let mut library = batch_library();
        let sessions: Vec<_> = (0..300)
            .map(|index| {
                session(
                    SessionProvider::Codex,
                    &uuid::Uuid::from_u128(index + 1).to_string(),
                    &format!("Task {index:03}"),
                )
            })
            .collect();
        library.replace_catalog(catalog(sessions));
        library.checked = library
            .catalog
            .sessions
            .iter()
            .take(250)
            .map(|session| (session.provider, session.id.clone()))
            .collect();
        library.page = 3;
        let page = library.page_reference();
        library.select_visible(&page);
        assert_eq!(library.checked.len(), 250);
        assert!(library.bulk_notice.is_some());
        library.checked.clear();
        library.page = 0;
        library.select_visible(&page);
        assert!(library.checked.is_empty());
    }
    #[test]
    fn refresh_preserves_provider_and_session_identity_after_reorder() {
        let mut library = library();
        library.replace_catalog(catalog(vec![
            session(SessionProvider::Codex, "one", "First"),
            session(SessionProvider::Claude, "two", "Second"),
        ]));
        library.step(1);
        let mut next = library.catalog.clone();
        next.sessions.reverse();
        library.replace_catalog(next);
        assert_eq!(library.selected_session().unwrap().id, "two");
        // The user's own filter change moves to the first match when the
        // chosen conversation is no longer listed.
        library.provider = Some(SessionProvider::Codex);
        library.apply_filters();
        assert_eq!(library.selected_session().unwrap().id, "one");
    }
    #[test]
    fn hidden_selection_cannot_resume_and_filters_reconcile() {
        let mut library = library();
        library.replace_catalog(catalog(vec![
            session(SessionProvider::Codex, "one", "Repair parser"),
            session(SessionProvider::Claude, "two", "Fix renderer"),
        ]));
        library.query = "renderer claude".into();
        library.apply_filters();
        assert_eq!(library.selected_session().unwrap().id, "two");
        library.query = "no matches".into();
        library.apply_filters();
        assert!(library.selected_session().is_none());
        library.step(1);
        assert!(library.selected.is_none());
    }
    #[test]
    fn live_filter_uses_process_evidence_independent_of_historical_activity() {
        let mut library = library();
        let mut snapshot = catalog(vec![
            session(SessionProvider::Codex, "one", "Done"),
            session(SessionProvider::Claude, "two", "Old working event"),
        ]);
        snapshot.sessions[1].status = SessionStatus::Working;
        snapshot
            .live_processes
            .push(jterm_core::agent_sessions::LiveSessionProcess {
                provider: SessionProvider::Codex,
                id: "one".into(),
                pid: 42,
            });
        library.replace_catalog(snapshot);
        library.live_only = true;
        library.apply_filters();
        assert_eq!(library.filtered().len(), 1);
        assert_eq!(library.selected_session().unwrap().id, "one");
        let mut next = library.catalog.clone();
        next.live_processes.clear();
        library.replace_catalog(next);
        // The refresh hid the selection; it is kept, not replaced.
        assert!(library.selected_session().is_none());
        assert_eq!(library.selected.as_ref().unwrap().1, "one");
        assert!(library.selection_hidden());
    }
    #[test]
    fn pages_reach_every_session_and_unchanged_refresh_preserves_navigation() {
        let mut library = library();
        let sessions = (0..205)
            .map(|i| {
                let mut s = session(SessionProvider::Codex, &format!("session-{i:03}"), "Task");
                s.updated_at_ms = i;
                s
            })
            .collect();
        library.replace_catalog(catalog(sessions));
        assert_eq!(library.filtered().len(), 205);
        library.step(PAGE_SIZE as isize);
        assert_eq!(library.page, 1);
        assert_eq!(library.selected_position(), Some(80));
        let key = library.selected.clone();
        assert!(!library.replace_catalog(library.catalog.clone()));
        assert_eq!(library.selected, key);
        assert_eq!(library.page, 1);
        library.step(isize::MAX);
        assert_eq!(library.selected_position(), Some(204));
        assert_eq!(library.page, 2);
        library.step(isize::MIN);
        assert_eq!(library.selected_position(), Some(0));
        assert_eq!(library.page, 0);
    }
    #[test]
    fn ranked_search_and_directory_scope_compose_and_reset() {
        let mut library = library();
        let mut title = session(SessionProvider::Codex, "title", "Fix renderer");
        title.cwd = "/work/repo/src".into();
        let mut incidental = session(SessionProvider::Codex, "preview", "Other task");
        incidental.preview = "renderer".into();
        incidental.cwd = "/work/repo-other".into();
        incidental.updated_at_ms = 999;
        library.replace_catalog(catalog(vec![incidental, title]));
        library.query = "renderer".into();
        library.selected = None;
        library.apply_filters();
        assert_eq!(library.selected_session().unwrap().id, "title");
        library.project = Some("/work/repo".into());
        library.project_only = true;
        library.apply_filters();
        assert_eq!(library.filtered().len(), 1);
        library.clear_filters();
        assert_eq!(library.filtered().len(), 2);
        // Clearing is the user's own edit: the top hit of the full library
        // ("preview" is now the most recent) is selected, as everywhere.
        assert_eq!(library.filtered()[0].id, "preview");
        assert_eq!(library.selected_session().unwrap().id, "preview");
    }
    fn until_library(library: &mut SessionLibrary, ready: impl Fn(&SessionLibrary) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            library.poll();
            if ready(library) {
                return;
            }
            assert!(Instant::now() < deadline, "library worker did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    #[test]
    fn durable_metadata_reprojects_pins_recent_receipts_and_reload() {
        let root =
            std::env::temp_dir().join(format!("frost-library-projection-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = root.join("library.json");
        let mut library = SessionLibrary::with_store(SessionLibraryStore::with_path(path.clone()));
        let first = "11111111-1111-4111-8111-111111111111";
        let second = "22222222-2222-4222-8222-222222222222";
        let mut a = session(SessionProvider::Codex, first, "Pinned task");
        a.updated_at_ms = 1;
        let mut b = session(SessionProvider::Claude, second, "Newest task");
        b.updated_at_ms = 999;
        library.replace_catalog(catalog(vec![a, b]));
        until_library(&mut library, |s| s.store.is_loaded() && !s.store.is_busy());
        assert_eq!(library.filtered()[0].id, second);
        library
            .store
            .set_pinned(SessionProvider::Codex, first, true)
            .unwrap();
        until_library(&mut library, |s| {
            s.store.snapshot().is_pinned(SessionProvider::Codex, first)
        });
        assert_eq!(library.filtered()[0].id, first);
        library.pinned_only = true;
        library.reconcile();
        assert_eq!(library.filtered().len(), 1);
        library
            .store
            .record_resumed(SessionProvider::Claude, second)
            .unwrap();
        until_library(&mut library, |s| {
            s.store
                .snapshot()
                .last_resumed(SessionProvider::Claude, second)
                .is_some()
        });
        library
            .store
            .set_pinned(SessionProvider::Codex, first, false)
            .unwrap();
        until_library(&mut library, |s| {
            !s.store.snapshot().is_pinned(SessionProvider::Codex, first)
        });
        assert!(library.filtered().is_empty());
        assert!(library.selected_session().is_none());
        library.pinned_only = false;
        library.recent_only = true;
        library.sort = SessionSort::RecentlyResumed;
        library.reconcile();
        assert_eq!(library.filtered()[0].id, second);
        let mut reloaded = SessionLibrary::with_store(SessionLibraryStore::with_path(path));
        until_library(&mut reloaded, |s| s.store.is_loaded() && !s.store.is_busy());
        assert!(!reloaded
            .store
            .snapshot()
            .is_pinned(SessionProvider::Codex, first));
        assert!(reloaded
            .store
            .snapshot()
            .last_resumed(SessionProvider::Claude, second)
            .is_some());
        drop(reloaded);
        drop(library);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn explicit_navigation_and_close_cancel_queued_confirmation() {
        let mut library = library();
        library.replace_catalog(catalog(vec![session(
            SessionProvider::Codex,
            "one",
            "First",
        )]));
        library.pending_confirm = library.selected.clone();
        library.step(0);
        assert!(library.pending_confirm.is_none());
        library.pending_confirm = library.selected.clone();
        library.close();
        library.open = true;
        library.reconcile();
        assert!(library.pending_confirm.is_none());
    }
    #[test]
    fn manager_shortcut_and_palette_use_the_same_command() {
        assert_eq!(
            "agent:sessions"
                .parse::<crate::keybindings::Command>()
                .unwrap(),
            crate::keybindings::Command::AgentSessions
        );
        assert_eq!(
            crate::keybindings::KeyBindings::default_bindings().get_command("ctrl+shift+alt+g"),
            Some(crate::keybindings::Command::AgentSessions)
        );
    }

    #[test]
    fn organization_callbacks_belong_to_the_explicit_editor_opening() {
        let mut library = library();
        let id = "11111111-1111-4111-8111-111111111111";
        let key = (SessionProvider::Codex, id.to_owned());
        library.replace_catalog(catalog(vec![session(
            SessionProvider::Codex,
            id,
            "Original",
        )]));
        // A callback retained after close cannot open an editor or queue a save.
        library.begin_organization(&key);
        assert!(!library.editing());
        library.open = true;
        library.pending_confirm = Some(key.clone());
        library.begin_organization(&key);
        assert!(library.pending_confirm.is_none());
        let old = library.editor.as_ref().unwrap().reference.clone();
        library.organization_alias(&old, "First draft".into());
        library.cancel_organization(&old);
        library.begin_organization(&key);
        let current = library.editor.as_ref().unwrap().reference.clone();
        library.organization_alias(&current, "Current draft".into());
        library.organization_alias(&old, "Stale replacement".into());
        library.organization_tags(&old, "stale".into());
        library.cancel_organization(&old);
        library.save_organization(&old);
        let editor = library.editor.as_ref().unwrap();
        assert_eq!(editor.alias, "Current draft");
        assert!(editor.tags.is_empty());
        assert!(!editor.saving);
        library.close();
        library.save_organization(&current);
        assert!(!library.editing());
    }

    #[test]
    fn organizer_save_archive_search_and_project_views_share_durable_identity() {
        let root = std::env::temp_dir().join(format!("frost-organizer-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = root.join("library.json");
        let mut library = SessionLibrary::with_store(SessionLibraryStore::with_path(path.clone()));
        let first = "11111111-1111-4111-8111-111111111111";
        let second = "22222222-2222-4222-8222-222222222222";
        let mut a = session(SessionProvider::Codex, first, "Untitled conversation");
        a.cwd = "/work/repo/src".into();
        a.updated_at_ms = 100;
        let mut b = session(SessionProvider::Claude, second, "Another conversation");
        b.cwd = "/work/repo-other".into();
        library.replace_catalog(catalog(vec![a, b]));
        until_library(&mut library, |state| {
            state.store.is_loaded() && !state.store.is_busy()
        });
        library.open = true;
        library.begin_organization(&(SessionProvider::Codex, first.into()));
        let reference = library.editor.as_ref().unwrap().reference.clone();
        library.organization_alias(&reference, "\u{202e}hidden".into());
        library.save_organization(&reference);
        assert!(library.editor.as_ref().unwrap().notice.is_some());
        assert!(!library.editor.as_ref().unwrap().saving);
        assert!(library
            .store
            .snapshot()
            .alias(SessionProvider::Codex, first)
            .is_none());
        library.organization_alias(&reference, "Renderer release".into());
        library.organization_tags(&reference, "release, review".into());
        library.save_organization(&reference);
        assert!(library.editor.as_ref().unwrap().saving);
        // An edit racing the accepted save cannot relabel the committed transaction.
        library.organization_alias(&reference, "Late mutation".into());
        until_library(&mut library, |state| {
            !state.editing() && !state.store.is_busy()
        });
        assert_eq!(
            library
                .store
                .snapshot()
                .alias(SessionProvider::Codex, first),
            Some("Renderer release")
        );
        library.query = "tag:review provider:codex \"Renderer release\"".into();
        library.reconcile();
        assert_eq!(
            library
                .filtered()
                .iter()
                .map(|session| session.id.as_str())
                .collect::<Vec<_>>(),
            vec![first]
        );
        assert_eq!(library.filtered()[0].title, "Untitled conversation");
        library
            .store
            .set_archived(SessionProvider::Codex, first, true)
            .unwrap();
        until_library(&mut library, |state| {
            state
                .store
                .snapshot()
                .is_archived(SessionProvider::Codex, first)
        });
        assert!(library.filtered().is_empty());
        assert!(library.selected_session().is_none());
        library.archive = SessionArchiveFilter::Archived;
        library.reconcile();
        assert_eq!(library.filtered()[0].id, first);
        library.clear_filters();
        library.archive = SessionArchiveFilter::All;
        library.project_selection = Some("/work/repo".into());
        library.reconcile();
        assert_eq!(library.filtered().len(), 1);
        assert_eq!(library.filtered()[0].id, first);
        library.query = "is:unknown".into();
        library.reconcile();
        assert!(library.query_error.is_some());
        assert!(library.filtered().is_empty());
        library.close();
        drop(library);
        let mut reloaded = SessionLibrary::with_store(SessionLibraryStore::with_path(path));
        until_library(&mut reloaded, |state| {
            state.store.is_loaded() && !state.store.is_busy()
        });
        assert_eq!(
            reloaded
                .store
                .snapshot()
                .alias(SessionProvider::Codex, first),
            Some("Renderer release")
        );
        assert_eq!(
            reloaded
                .store
                .snapshot()
                .tags(SessionProvider::Codex, first),
            &["release", "review"]
        );
        assert!(reloaded
            .store
            .snapshot()
            .is_archived(SessionProvider::Codex, first));
        drop(reloaded);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn live(
        provider: SessionProvider,
        id: &str,
        pid: u32,
    ) -> jterm_core::agent_sessions::LiveSessionProcess {
        jterm_core::agent_sessions::LiveSessionProcess {
            provider,
            id: id.into(),
            pid,
        }
    }

    /// Let the shown warning reach the age at which "Resume anyway" counts.
    fn age_resume_warning(library: &mut SessionLibrary) {
        let warning = library.resume_warning.as_mut().expect("a warning is shown");
        warning.shown_at = Instant::now()
            .checked_sub(SESSION_RESUME_ANYWAY_DELAY)
            .expect("the monotonic clock is past the delay");
    }

    #[test]
    fn a_resume_anyway_covers_only_the_attempt_it_started() {
        let mut library = library();
        library.open = true;
        let mut snapshot = catalog(vec![session(SessionProvider::Codex, "busy", "Shared")]);
        snapshot
            .live_processes
            .push(live(SessionProvider::Codex, "busy", 4242));
        library.replace_catalog(snapshot);
        library.selected = Some((SessionProvider::Codex, "busy".into()));
        library.sync_preflight();
        let busy = library.selected_session().unwrap().clone();
        assert!(!library.admit_resume(&busy), "the first request warns");
        age_resume_warning(&mut library);
        assert!(library.admit_resume(&busy), "Resume anyway");
        library.pending_confirm = Some(session_key(&busy));
        // Its readiness check fails, for example because the CLI is missing.
        library.abandon_resume(Some("codex was not found".into()));
        assert!(library.pending_confirm.is_none());
        assert_eq!(library.notice.as_deref(), Some("codex was not found"));
        assert!(library.resume_warning().is_none());
        assert!(
            !library.admit_resume(&busy),
            "after fixing it, the next Resume warns again instead of launching"
        );
        // Every way an armed attempt ends without a CLI withdraws it.
        let source = include_str!("agent_sessions.rs");
        let body = |start: &str| {
            source
                .split(start)
                .nth(1)
                .unwrap()
                .split("\n    }\n")
                .next()
                .unwrap()
                .to_owned()
        };
        let finish = body("pub(crate) fn finish_pending_agent_resume(");
        assert!(finish.contains("self.agent_sessions.abandon_resume(None);"));
        assert!(finish.contains("self.agent_sessions.abandon_resume(Some(error));"));
        let launch = body("fn launch_checked_agent_session(");
        assert_eq!(
            launch.matches("abandon_resume(Some(").count(),
            3,
            "the managed-launch validation has its own guarded failure exit"
        );
    }

    #[test]
    fn opening_replaces_a_selection_the_current_filters_no_longer_list() {
        let mut library = library();
        library.replace_catalog(catalog(vec![
            session(SessionProvider::Codex, "one", "First"),
            session(SessionProvider::Claude, "two", "Second"),
        ]));
        library.selected = Some((SessionProvider::Claude, "two".into()));
        library.sync_preflight();
        // A filter kept from the previous opening no longer lists it.
        library.provider = Some(SessionProvider::Codex);
        library.open = true;
        library.adopt_listed_selection();
        assert_eq!(library.selected_session().unwrap().id, "one");
        assert!(!library.selection_hidden());
        // A selection the filters still list survives reopening.
        library.provider = None;
        library.selected = Some((SessionProvider::Claude, "two".into()));
        library.adopt_listed_selection();
        assert_eq!(library.selected_session().unwrap().id, "two");
        // A background refresh still never replaces a selection.
        library.provider = Some(SessionProvider::Codex);
        library.reconcile();
        assert!(library.selection_hidden());
        // Opening runs one installation check, not a second refresh of it.
        let source = include_str!("agent_sessions.rs");
        let refresh = source
            .split("    pub fn refresh(&mut self) {")
            .nth(1)
            .unwrap()
            .split("\n    }\n")
            .next()
            .unwrap();
        assert!(refresh.contains("if !self.sync_preflight() {"));
        let main = include_str!("main.rs");
        let toggle = main
            .split("Message::AgentSessionsToggle => {")
            .nth(1)
            .unwrap()
            .split("Message::AgentSessionsSurface")
            .next()
            .unwrap();
        assert!(toggle.contains("self.agent_sessions.open_view();"));
        assert!(!toggle.contains("reconcile()"));
    }

    #[test]
    fn the_users_own_search_and_filter_edits_select_the_best_match() {
        let mut library = library();
        library.replace_catalog(catalog(vec![
            session(SessionProvider::Codex, "one", "Renderer review"),
            session(SessionProvider::Claude, "two", "Renderer fix"),
        ]));
        assert!(library.set_query("renderer".into()));
        let order: Vec<_> = library
            .filtered()
            .iter()
            .map(|session| session_key(session))
            .collect();
        assert_eq!(order.len(), 2);
        assert_eq!(library.selected.as_ref(), Some(&order[0]));
        // The second hit is chosen, then the user edits the filters while it
        // is still listed: type-then-Enter must resume the new top hit.
        library.selected = Some(order[1].clone());
        library.sync_preflight();
        library.sort = SessionSort::Relevance;
        library.apply_filters();
        assert_eq!(library.selected.as_ref(), Some(&order[0]));
        library.selected = Some(order[1].clone());
        library.clear_filters();
        assert_eq!(
            library.selected_session().map(session_key),
            library
                .filtered()
                .first()
                .map(|session| session_key(session))
        );

        // An implausible paste is refused whole and the search is kept.
        let before = library.query.clone();
        assert!(!library.set_query("x".repeat(QUERY_INPUT_LIMIT + 1)));
        assert_eq!(library.query, before);
        assert!(library
            .query_notice
            .as_deref()
            .is_some_and(|notice| notice.contains("4096-byte limit")));
        // Over core's limit but plausible: kept whole, explained, no matches.
        let long = format!("{} -tag:done", "x".repeat(SESSION_QUERY_MAX_BYTES));
        assert!(library.set_query(long));
        assert!(library.query.ends_with("-tag:done"));
        assert!(library.query_notice.is_none());
        assert!(library.query_error.is_some());
        assert!(library.filtered().is_empty());
        let main = include_str!("main.rs");
        let query = main
            .split("Message::AgentSessionsQuery(query) => {")
            .nth(1)
            .unwrap()
            .split("Message::AgentSessionsProvider(")
            .next()
            .unwrap();
        assert!(query.contains("self.agent_sessions.set_query(query);"));
    }

    #[test]
    fn the_users_own_archive_explains_why_the_selection_left_the_view() {
        const ONE: &str = "11111111-1111-4111-8111-111111111111";
        const TWO: &str = "22222222-2222-4222-8222-222222222222";
        let mut library = library();
        library.open = true;
        library.replace_catalog(catalog(vec![
            session(SessionProvider::Codex, ONE, "First"),
            session(SessionProvider::Codex, TWO, "Second"),
        ]));
        settle_library(&mut library);
        library.selected = Some((SessionProvider::Codex, ONE.into()));
        library.sync_preflight();
        let key = (SessionProvider::Codex, ONE.to_string());
        library
            .store
            .set_archived(SessionProvider::Codex, ONE, true)
            .unwrap();
        library.note_own_change(key.clone(), OwnChange::Archived);
        settle_library(&mut library);
        // Never retargeted: the archived conversation stays selected but
        // detached, and the manager says the user's own change moved it.
        assert_eq!(library.selected.as_ref(), Some(&key));
        assert!(library.selection_hidden());
        assert_eq!(library.left_view, Some(OwnChange::Archived.left_view()));
        assert!(library.own_change.is_none());
        // Choosing a conversation ends the explanation.
        library.step(1);
        assert!(library.selected_session().is_some());
        assert!(library.left_view.is_none());

        // A change that keeps the row listed explains nothing.
        library.archive = SessionArchiveFilter::All;
        library.apply_filters();
        let listed = library.selected.clone().unwrap();
        library.store.set_pinned(listed.0, &listed.1, true).unwrap();
        library.note_own_change(listed, OwnChange::Unpinned);
        settle_library(&mut library);
        assert!(library.own_change.is_none());
        assert!(library.left_view.is_none());
        let main = include_str!("main.rs");
        for (handler, change) in [
            (
                "Message::AgentSessionsPin((provider, id)) => {",
                "OwnChange::Unpinned",
            ),
            (
                "Message::AgentSessionsArchive((provider, id)) => {",
                "OwnChange::Archived",
            ),
        ] {
            let body = main
                .split(handler)
                .nth(1)
                .unwrap()
                .split("            Message::")
                .next()
                .unwrap();
            assert!(body.contains(change), "{handler}");
        }
    }

    #[test]
    fn background_refresh_keeps_a_hidden_selection_and_never_auto_launches_another() {
        let mut library = library();
        library.open = true;
        library.replace_catalog(catalog(vec![
            session(SessionProvider::Codex, "one", "First"),
            session(SessionProvider::Claude, "two", "Second"),
            session(SessionProvider::Codex, "three", "Third"),
        ]));
        library.selected = Some((SessionProvider::Claude, "two".into()));
        library.sync_preflight();
        // An armed resume waits for its own identity's readiness check.
        library.pending_confirm = library.selected.clone();
        let mut refreshed = library.catalog.clone();
        refreshed.sessions.retain(|session| session.id != "two");
        assert!(library.replace_catalog(refreshed));
        assert_eq!(
            library.selected,
            Some((SessionProvider::Claude, "two".into())),
            "a refresh must not retarget the selection to the row that moved up"
        );
        assert!(library.selection_hidden());
        assert!(library.selected_session().is_none());
        assert_eq!(library.selected_key(), None, "resume and organize pause");
        assert!(
            library.pending_confirm.is_none(),
            "the armed resume is withdrawn"
        );
        assert!(matches!(
            library.preflight.state(),
            SessionPreflightState::Idle
        ));
        // When the identity returns it is selected again, but nothing launches
        // until the user confirms anew.
        let mut restored = library.catalog.clone();
        restored
            .sessions
            .push(session(SessionProvider::Claude, "two", "Second"));
        assert!(library.replace_catalog(restored));
        assert_eq!(library.selected_session().unwrap().id, "two");
        assert!(library.pending_confirm.is_none());
        // From a hidden selection, explicit navigation enters the list at the
        // edge it points to instead of skipping the first match.
        library.selected = Some((SessionProvider::Codex, "gone".into()));
        library.step(1);
        assert_eq!(library.selected_position(), Some(0));
        library.selected = Some((SessionProvider::Codex, "gone".into()));
        library.step(-1);
        assert_eq!(library.selected_position(), Some(library.visible.len() - 1));
    }

    #[test]
    fn user_filter_changes_select_the_first_match() {
        let mut library = library();
        library.replace_catalog(catalog(vec![
            session(SessionProvider::Codex, "alpha", "Alpha renderer"),
            session(SessionProvider::Claude, "beta", "Beta renderer"),
            session(SessionProvider::Codex, "gamma", "Gamma parser"),
        ]));
        library.selected = Some((SessionProvider::Claude, "beta".into()));
        library.query = "renderer".into();
        library.apply_filters();
        let top = |library: &SessionLibrary| library.filtered()[0].id.clone();
        assert_eq!(library.selected_session().unwrap().id, top(&library));
        library.selected = Some((SessionProvider::Claude, "beta".into()));
        library.sort = library.next_sort();
        library.apply_filters();
        assert_eq!(
            library.selected_session().unwrap().id,
            top(&library),
            "a still-listed selection also yields to the new top hit"
        );
        library.query = "parser".into();
        library.apply_filters();
        assert_eq!(library.selected_session().unwrap().id, "gamma");
    }

    #[test]
    fn live_conflict_requires_a_second_request_for_that_exact_identity() {
        let mut library = library();
        library.open = true;
        let mut snapshot = catalog(vec![
            session(SessionProvider::Codex, "busy", "Running elsewhere"),
            session(SessionProvider::Codex, "free", "Quiet"),
        ]);
        snapshot
            .live_processes
            .push(live(SessionProvider::Codex, "busy", 4242));
        library.replace_catalog(snapshot);
        library.selected = Some((SessionProvider::Codex, "busy".into()));
        library.sync_preflight();
        let busy = library.selected_session().unwrap().clone();
        assert!(!library.admit_resume(&busy), "the first request only warns");
        let warning = library.resume_warning().unwrap().clone();
        assert_eq!(warning.key, (SessionProvider::Codex, "busy".to_string()));
        assert!(warning.text.contains("PID 4242"), "{}", warning.text);
        assert!(library.pending_confirm.is_none());
        // The second click of a double-click (or a quick second Enter) lands
        // on "Resume anyway" before anyone could read the warning.
        assert!(
            !library.admit_resume(&busy),
            "an immediate repeat cannot confirm the warning it raised"
        );
        assert_eq!(
            library.resume_warning().unwrap().shown_at,
            warning.shown_at,
            "an early repeat neither confirms nor restarts the delay"
        );
        age_resume_warning(&mut library);
        assert!(library.admit_resume(&busy), "Resume anyway admits it");

        // Escape withdraws the warning first and keeps the manager open.
        assert!(library.cancel_resume_warning());
        assert_eq!(library.notice.as_deref(), Some("Resume cancelled."));
        assert!(!library.cancel_resume_warning());
        assert!(!library.admit_resume(&busy), "a new request warns again");

        // Selecting another conversation retires the warning, and a
        // conversation without a live CLI is admitted at once.
        library.selected = Some((SessionProvider::Codex, "free".into()));
        library.sync_preflight();
        assert_eq!(library.selected_session().unwrap().id, "free");
        assert!(library.resume_warning.is_none());
        let free = library.selected_session().unwrap().clone();
        assert!(library.admit_resume(&free));

        // A refresh that no longer observes the process retires a warning,
        // and one that drops the identity hides it without confirming.
        library.selected = Some((SessionProvider::Codex, "busy".into()));
        library.sync_preflight();
        assert!(!library.admit_resume(&busy));
        let mut quiet = library.catalog.clone();
        quiet.live_processes.clear();
        library.replace_catalog(quiet);
        assert!(library.resume_warning.is_none());
        assert!(library.admit_resume(&busy));
        let mut busy_again = library.catalog.clone();
        busy_again
            .live_processes
            .push(live(SessionProvider::Codex, "busy", 7));
        library.replace_catalog(busy_again);
        assert!(!library.admit_resume(&busy));
        let mut removed = library.catalog.clone();
        removed.sessions.retain(|session| session.id != "busy");
        library.replace_catalog(removed);
        assert!(library.resume_warning.is_none());
        assert!(library.resume_warning().is_none());
    }

    #[test]
    fn resume_and_copy_actions_are_bound_to_the_rendered_identity() {
        let main = include_str!("main.rs");
        assert!(main.contains("AgentSessionsResume(agent_sessions::SessionKey),"));
        assert!(main.contains("AgentSessionsCopy(agent_sessions::SessionKey),"));
        assert!(
            main.contains("Message::AgentSessionsResume(key) => self.resume_agent_session(&key),")
        );
        assert!(main.contains(
            "Message::AgentSessionsCopy(key) => return self.copy_agent_session_command(&key),"
        ));
        let source = include_str!("agent_sessions.rs");
        for start in [
            "pub(crate) fn resume_agent_session(",
            "pub(crate) fn copy_agent_session_command(",
        ] {
            let body = source
                .split(start)
                .nth(1)
                .unwrap()
                .split("\n    }\n")
                .next()
                .unwrap();
            assert!(
                body.contains(".filter(|session| session_key(session) == *key)"),
                "{start} must refuse a stale identity"
            );
        }
        let copy = source
            .split("pub(crate) fn copy_agent_session_command(")
            .nth(1)
            .unwrap()
            .split("\n    }\n")
            .next()
            .unwrap();
        // The background check computed the command: copying never checks
        // the project directory or history file on the UI thread.
        assert!(copy.contains("state.preflight.command(session)"));
        assert!(!copy.contains("resume_launch"));
        assert!(copy.contains("\"Copied resume command\""));
        assert!(
            !copy.contains("ready_launch"),
            "never the resolved spawn argv"
        );
        // The search keeps the user's complete text.
        let query = main
            .split("Message::AgentSessionsQuery(query) => {")
            .nth(1)
            .unwrap()
            .split("Message::AgentSessionsProvider(")
            .next()
            .unwrap();
        assert!(!query.contains("visible_bounded"));
    }

    #[test]
    fn hidden_or_moved_selection_has_no_actionable_key() {
        let mut library = library();
        library.replace_catalog(catalog(vec![
            session(SessionProvider::Codex, "one", "First"),
            session(SessionProvider::Claude, "two", "Second"),
        ]));
        library.selected = Some((SessionProvider::Claude, "two".into()));
        assert_eq!(
            library.selected_key(),
            Some((SessionProvider::Claude, "two".into()))
        );
        library.query = "First".into();
        library.reconcile();
        assert_eq!(library.selected_key(), None);
        assert!(library.selection_hidden());
    }

    #[test]
    fn long_queries_are_kept_whole_and_explained_by_core() {
        let mut library = library();
        library.replace_catalog(catalog(vec![session(
            SessionProvider::Codex,
            "one",
            "Renderer",
        )]));
        // A long query keeps its trailing exclusion instead of being cut.
        let long = format!("title:\"{}\" -tag:done", "renderer ".repeat(70).trim_end());
        assert!(long.len() > 512);
        library.query = long.clone();
        library.apply_filters();
        assert_eq!(library.query, long);
        assert!(library.query_error.is_none());
        library.query = "x".repeat(4097);
        library.apply_filters();
        assert!(library.query_error.is_some());
        assert!(library.filtered().is_empty());
    }

    #[test]
    fn editor_validates_live_against_core_byte_limits() {
        let mut library = library();
        let id = "11111111-1111-4111-8111-111111111111";
        let key = (SessionProvider::Codex, id.to_owned());
        library.replace_catalog(catalog(vec![session(SessionProvider::Codex, id, "Title")]));
        library.open = true;
        library.begin_organization(&key);
        let reference = library.editor.as_ref().unwrap().reference.clone();
        assert!(library.editor.as_ref().unwrap().invalid.is_none());
        // 54 three-byte characters exceed the 160-byte name limit while
        // staying far below the old 512-character cut.
        let over = "名".repeat(SESSION_ALIAS_MAX_BYTES / 3 + 1);
        library.organization_alias(&reference, over.clone());
        let editor = library.editor.as_ref().unwrap();
        assert_eq!(editor.alias, over, "the draft is kept, not truncated");
        assert_eq!(
            editor.invalid,
            validate_session_details(&over, "").err(),
            "the editor shows core's own explanation"
        );
        library.save_organization(&reference);
        assert!(!library.editor.as_ref().unwrap().saving);
        assert!(!library.store.is_saving(), "an invalid draft never queues");
        let tags = (0..=SESSION_TAG_LIMIT)
            .map(|index| format!("t{index}"))
            .collect::<Vec<_>>()
            .join(",");
        library.organization_alias(&reference, "Renderer".into());
        library.organization_tags(&reference, tags);
        assert!(library.editor.as_ref().unwrap().invalid.is_some());
        library.organization_tags(&reference, "release, review".into());
        assert!(library.editor.as_ref().unwrap().invalid.is_none());
        // Only an implausible paste is refused whole, keeping the draft.
        library.organization_alias(&reference, "x".repeat(ALIAS_INPUT_LIMIT + 1));
        let editor = library.editor.as_ref().unwrap();
        assert_eq!(editor.alias, "Renderer");
        assert!(editor.notice.is_some());
    }

    #[test]
    fn periodic_refresh_follows_an_explicit_open_and_sort_cycles_core_order() {
        let mut library = library();
        library.open = true;
        library.poll();
        assert!(
            !library.scanner.is_scanning(),
            "only the explicit opening refresh arms periodic rescans"
        );
        let mut seen = Vec::new();
        for _ in 0..SessionSort::ALL.len() {
            seen.push(library.sort);
            library.sort = library.next_sort();
        }
        assert_eq!(seen, SessionSort::ALL);
        assert_eq!(library.sort, SessionSort::ALL[0]);
    }
}

#[cfg(test)]
mod workspace_navigation_tree_tests {
    use super::{workspace_navigation_child, workspace_navigation_key};
    use crate::test_renderer::{software_renderer, HeadlessRenderer};
    use iced::advanced::{layout, widget::Tree};
    use iced::widget::{button, keyed, text};
    use iced::{Element, Size};

    fn view(conversations: &[&str]) -> Element<'static, String, iced::Theme, HeadlessRenderer> {
        let mut rows = keyed::Column::new()
            .push(
                1_u64,
                workspace_navigation_child(text("No CLI conversations")),
            )
            .push(2, workspace_navigation_child(text("API CONVERSATIONS")));
        for conversation in conversations {
            rows = rows.push(
                workspace_navigation_key(("api", conversation)),
                workspace_navigation_child(crate::widget_identity_scope::scope_key(
                    ("workspace-api", (*conversation).to_owned()),
                    button(text((*conversation).to_owned())).on_press((*conversation).to_owned()),
                )),
            );
        }
        rows.push(3, workspace_navigation_child(text("TASK CONVERSATIONS")))
            .into()
    }

    #[test]
    fn workspace_navigation_hydration_reconciles_different_widget_kinds() {
        let renderer = software_renderer();
        let mut tree = Tree::new(view(&[]).as_widget());
        // The async host catalog inserts scoped rows before an existing plain
        // header. Keyed Column can reuse that header's tree for the new row.
        for conversations in [
            vec!["api-a", "api-b"],
            vec!["api-b", "api-a"],
            vec!["api-b"],
            vec![],
            vec!["api-c"],
        ] {
            let mut element = view(&conversations);
            tree.diff(element.as_widget());
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, Size::new(300.0, 600.0)),
            );
            assert_eq!(tree.children.len(), conversations.len() + 3);
            assert_eq!(node.children().len(), conversations.len() + 3);
        }
    }
}

impl SessionLibrary {
    fn desktop_snapshot(
        &mut self,
        terminals: impl Iterator<Item = (usize, bool)>,
    ) -> Vec<(jterm_core::desktop_sessions::Session, usize, usize)> {
        if self.bindings.is_empty() {
            return Vec::new();
        }
        let panes: HashMap<_, _> = terminals
            .enumerate()
            .filter_map(|(index, (id, hold_after_exit))| (!hold_after_exit).then_some((id, index)))
            .collect();
        // A missing catalog entry can return after a rescan. Only the live
        // terminal list can retire a binding, even when its pane moved.
        self.bindings.retain(|_, id| panes.contains_key(id));
        if self.bindings.is_empty() {
            return Vec::new();
        }
        let candidates: HashSet<_> = self
            .bindings
            .keys()
            .map(|(provider, id, _)| (*provider, id.as_str()))
            .collect();
        self.catalog
            .sessions
            .iter()
            .filter(|s| candidates.contains(&(s.provider, s.id.as_str())))
            .filter_map(|session| {
                let id = *self.bindings.get(&open_session_key(session))?;
                Some((
                    jterm_core::desktop_sessions::Session::from_agent(session, id.to_string())?,
                    panes[&id],
                    id,
                ))
            })
            .collect()
    }
}

impl crate::Frost {
    pub(crate) fn has_desktop_agent_sessions(&self) -> bool {
        !self.agent_sessions.bindings.is_empty()
    }
    pub(crate) fn sync_desktop_sessions(&mut self) {
        let identities = self
            .agent_sessions
            .desktop_snapshot(self.sessions.iter().map(|s| (s.id, s.hold_after_exit)));
        if self.agent_sessions.desktop_bridge.is_none() {
            if self.agent_sessions.bindings.is_empty() {
                return;
            }
            self.agent_sessions.desktop_bridge = Some(jterm_core::desktop_sessions::Bridge::new(
                "frost",
                None,
                || {},
            ));
        }
        // Publish the empty snapshot too, to withdraw the last closed pane.
        self.agent_sessions
            .desktop_bridge
            .as_ref()
            .unwrap()
            .publish(identities.iter().map(|(s, _, _)| s.clone()).collect());
        let requests = self.agent_sessions.desktop_bridge.as_ref().unwrap().poll();
        for request in requests {
            let success = if let Some((_, index, id)) = identities.iter().find(|(s, _, _)| {
                s.session_id == request.session_id && s.pane_id == request.pane_id
            }) {
                if self.focus_session(*index)
                    && self.sessions.get(self.active).is_some_and(|s| s.id == *id)
                {
                    self.tabs[self.active_tab].zoomed = false;
                    self.reference_navigation_drawer = false;
                    self.agent_sessions.close();
                    self.agent_sessions.workspace_pending = false;
                    self.agent_sessions.workspace_task = None;
                    self.ai_chats.close(self.config.ai_redact_secrets);
                    self.relayout();
                    self.refresh_active_context();
                    true
                } else {
                    false
                }
            } else {
                false
            };
            self.agent_sessions
                .desktop_bridge
                .as_ref()
                .unwrap()
                .acknowledge(request, success);
        }
    }
}
