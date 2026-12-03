//! Agent mode state — a multi-turn LLM that proposes shell commands, watches
//! their output, and iterates. The protocol state machine, provider client,
//! transport, and redaction live in `jterm_core` (shared with anvil/2/4);
//! this module holds frost's UI-facing session driver. The iced view and
//! message routing live in `main.rs`, mirroring `command_palette.rs`.
//!
//! ## Safety model (immutable, by design)
//!
//! 1. **Per-command approval.** Every proposed command renders as an
//!    Approve/Edit/Reject card; nothing reaches the PTY without a click.
//! 2. **Dangerous-command flagging** via `jterm_core::agent::is_dangerous`.
//! 3. **Single session, single binding.** At most one agent session, bound
//!    to the terminal session (stable id) it was opened on.
//! 4. **Turn cap** from `agent_max_turns`.
//! 5. **Strict correlation.** An OSC 133 completion becomes an observation
//!    only when it carries the locally armed one-shot approval generation and
//!    its prompt-excluded command text exactly equals the reviewed command.

use crate::config::Config;
use crate::terminal::CompletedCommand;
use jterm_core::agent::{
    AgentSession, AgentSessionEpoch, AgentSessionSnapshot, AgentSnapshotError, AgentState,
    ModelOutcome, ProposalId, Turn, MAX_AGENT_SNAPSHOT_JSON_BYTES,
};
use jterm_core::ai::{AiCancellationToken, AiClient, BlockContext};
use std::path::Path;

use crate::agent_model_stream::MAX_AGENT_MODEL_REPLY_BYTES;
/// Live Agent-panel composer budget: same 16 KiB envelope `submit_user`
/// and native follow-up already refuse, so iced cannot hold more than the
/// session will accept.
pub(crate) const MAX_AGENT_COMPOSER_BYTES: usize =
    crate::agent_task::NATIVE_AGENT_FOLLOW_UP_MAX_BYTES;

fn snapshot_path() -> Option<std::path::PathBuf> {
    Some(dirs::config_dir()?.join("frost").join("agent_session.json"))
}

/// Atomically claim the persisted snapshot and consume it into a session.
///
/// A read followed by a separate delete lets two windows opening at the same
/// moment both restore the same transcript, and loses the session entirely if
/// the process dies between the two calls. Claiming first means exactly one
/// caller ever sees the file. Evidence that cannot become a session is left at
/// the claim path instead of being deleted, so a corrupt or hostile snapshot
/// stays available for inspection and is never restored by a later opener.
fn claim_snapshot_session(path: &Path) -> Option<AgentSession> {
    match jterm_core::agent::try_claim_session_file(path) {
        Ok(jterm_core::agent::SessionClaim::Vacant) => None,
        Ok(jterm_core::agent::SessionClaim::Restored(session)) => Some(session),
        Ok(jterm_core::agent::SessionClaim::Quarantined { path, error }) => {
            log::warn!(
                "agent: quarantined an unusable session snapshot at {}: {error}",
                path.display()
            );
            None
        }
        Err(error) => {
            log::warn!(
                "agent: could not atomically claim session snapshot {}: {error}",
                path.display()
            );
            None
        }
    }
}

/// Read an Agent snapshot through frost's descriptor-validated, bounded
/// persistence path. Any unsafe, corrupt, or missing entry simply falls back
/// to a fresh session. Production restores go through [`claim_snapshot_session`],
/// which claims the file before reading it.
#[cfg(test)]
fn read_snapshot_file(path: &Path) -> Option<AgentSessionSnapshot> {
    let encoded =
        crate::persistence::read_text_bounded(path, MAX_AGENT_SNAPSHOT_JSON_BYTES as u64).ok()?;
    AgentSessionSnapshot::from_json(&encoded).ok()
}

fn persist_session_to_path(path: &Path, session: Option<&AgentSession>) {
    if session.is_some_and(|session| {
        session.transcript().iter().any(|turn| {
            matches!(
                turn,
                Turn::AssistantProposed { command, .. }
                    if crate::review_text::validate_single_line(
                        command,
                        crate::review_text::MAX_AGENT_COMMAND_BYTES,
                    )
                    .is_err()
            )
        })
    }) {
        log::warn!("agent: refusing to persist an unsafe proposal command");
        return;
    }
    if let Some(snapshot) = session.and_then(AgentSession::snapshot) {
        if let Err(error) = write_snapshot_file(path, &snapshot) {
            log::warn!("agent: could not persist session: {error}");
        }
    }
}

fn proposal_command(session: &AgentSession, proposal_id: ProposalId) -> Option<&str> {
    session.transcript().iter().find_map(|turn| match turn {
        Turn::AssistantProposed { id, command, .. } if *id == proposal_id => Some(command.as_str()),
        _ => None,
    })
}

fn accept_model_reply_compat(session: &mut AgentSession, raw: &str) -> Result<(), String> {
    let checkpoint = session.snapshot();
    let outcome = session
        .accept_model_reply(raw)
        .map_err(|error| error.to_string())?;
    let ModelOutcome::Proposal { command, .. } = outcome else {
        return Ok(());
    };
    let Err(error) = crate::review_text::validate_single_line(
        &command,
        crate::review_text::MAX_AGENT_COMMAND_BYTES,
    ) else {
        return Ok(());
    };

    let message = format!("model proposal rejected before display: {error}");
    if let Some(snapshot) = checkpoint {
        match AgentSession::restore(snapshot) {
            Ok(mut restored) => {
                // Rearm only the local state machine before recording this
                // already-received reply's rejection. No transport is started.
                if restored.can_retry_model() {
                    let _ = restored.retry_model();
                }
                let _ = restored.model_failed(message.clone());
                *session = restored;
            }
            Err(_) => session.cancel(),
        }
    } else {
        session.cancel();
    }
    Err(message)
}

/// Serialize and atomically replace an Agent snapshot under the exact jagent
/// byte budget, avoiding the pinned core's legacy predictable staging path.
fn write_snapshot_file(
    path: &Path,
    snapshot: &AgentSessionSnapshot,
) -> Result<(), AgentSnapshotError> {
    let encoded = snapshot.to_json()?;
    crate::persistence::write_snapshot_atomic(
        path,
        encoded.as_bytes(),
        MAX_AGENT_SNAPSHOT_JSON_BYTES as u64,
    )
    .map_err(|error| AgentSnapshotError::Encode(format!("write {}: {error}", path.display())))
}

pub fn client_from_config(config: &Config) -> Result<AiClient, String> {
    // Keep endpoint-aware key selection and credential-file safety identical
    // to the shared transport. A local resolver must not send an OpenAI key
    // to a Moonshot/Kimi endpoint or normalize malformed credential bytes.
    AiClient::from_settings(&jterm_core::ai::AiSettings {
        enabled: config.ai_enabled,
        provider: config.ai_provider.clone(),
        api_key_file: jterm_core::ai::resolve_api_key_file(config.ai_api_key_file.as_deref()),
        model: config.ai_model.clone(),
        base_url: config.ai_base_url.clone(),
        max_tokens: config.ai_max_tokens,
        temperature: config.ai_temperature,
        redact_secrets: config.ai_redact_secrets,
    })
    .map_err(|error| error.to_string())
}

/// Everything the update loop needs to launch one model request on a
/// background task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelRequestIdentity {
    pub epoch: AgentSessionEpoch,
    pub generation: u64,
}

/// Identity captured when a proposal action is rendered. Proposal IDs restart
/// on task replacement, so a queued action must also name its original epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProposalRef {
    pub epoch: AgentSessionEpoch,
    pub id: ProposalId,
}

pub struct ModelRequest {
    pub identity: ModelRequestIdentity,
    pub client: AiClient,
    pub system: String,
    pub user: String,
    pub token: AiCancellationToken,
}

/// Human-readable fields extracted from a partial, still-streaming agent
/// reply. The protocol reply is one strict JSON object
/// (`{"action":…,"thought":…,"command"|"message":…}`), so raw deltas are
/// unreadable; this pulls out the string-field *contents* as they arrive.
/// Purely a live preview — the transcript is only ever fed the complete
/// reply through `AgentSession::accept_model_reply`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReplyPreview {
    pub thought: Option<String>,
    pub message: Option<String>,
    pub command: Option<String>,
}

impl ReplyPreview {
    pub fn is_empty(&self) -> bool {
        self.thought.is_none() && self.message.is_none() && self.command.is_none()
    }
}

/// Decode one JSON string body (opening quote already consumed). Escapes are
/// decoded; an escape truncated by the end of the fragment is dropped rather
/// than shown raw. Returns the content and whether the closing quote arrived.
fn parse_json_string(chars: &mut std::str::Chars) -> (String, bool) {
    let mut out = String::new();
    loop {
        let Some(c) = chars.next() else {
            return (out, false);
        };
        match c {
            '"' => return (out, true),
            '\\' => {
                let Some(escape) = chars.next() else {
                    return (out, false);
                };
                match escape {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000C}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let mut code = String::new();
                        for _ in 0..4 {
                            let Some(digit) = chars.next() else {
                                return (out, false);
                            };
                            code.push(digit);
                        }
                        // Lone surrogates fail `from_u32` and are dropped;
                        // this is a preview, not the recorded reply.
                        if let Some(decoded) =
                            u32::from_str_radix(&code, 16).ok().and_then(char::from_u32)
                        {
                            out.push(decoded);
                        }
                    }
                    _ => {}
                }
            }
            _ => out.push(c),
        }
    }
}

/// Best-effort extraction of `thought` / `message` / `command` values from a
/// possibly-incomplete reply. Tolerates one leading code fence (as
/// `parse_action` does) and an unterminated final string; anything that stops
/// scanning simply ends the preview — never an error, the complete reply is
/// still parsed strictly on arrival.
pub fn preview_model_reply(raw: &str) -> ReplyPreview {
    let mut preview = ReplyPreview::default();
    let trimmed = raw.trim_start();
    let body = match trimmed.strip_prefix("```") {
        // A fenced reply only becomes previewable once the fence line ends.
        Some(rest) => match rest.split_once('\n') {
            Some((_, tail)) => tail,
            None => return preview,
        },
        None => trimmed,
    };
    let Some(start) = body.find('{') else {
        return preview;
    };
    let mut chars = body[start + 1..].chars();
    loop {
        // Key: skip separators up to the next string; '}' ends the object.
        let key = loop {
            match chars.next() {
                Some('"') => {
                    let (key, closed) = parse_json_string(&mut chars);
                    if !closed {
                        return preview;
                    }
                    break key;
                }
                Some(c) if c.is_whitespace() || c == ',' => continue,
                _ => return preview,
            }
        };
        // Separator.
        loop {
            match chars.next() {
                Some(':') => break,
                Some(c) if c.is_whitespace() => continue,
                _ => return preview,
            }
        }
        // Value: only string values are previewed; the protocol has no other
        // value type, so anything else just ends the scan.
        let value = loop {
            match chars.next() {
                Some('"') => break parse_json_string(&mut chars).0,
                Some(c) if c.is_whitespace() => continue,
                _ => return preview,
            }
        };
        let slot = match key.as_str() {
            "thought" => &mut preview.thought,
            "message" => &mut preview.message,
            "command" => &mut preview.command,
            _ => continue,
        };
        if !value.is_empty() {
            *slot = Some(value);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedAgentExecution {
    pub command: String,
    pub generation: u64,
}

#[derive(Clone, Debug)]
struct PendingAgentExecution {
    proposal_id: ProposalId,
    command: String,
    generation: u64,
}

struct InFlightModelRequest {
    identity: ModelRequestIdentity,
    token: AiCancellationToken,
}

fn restored_history_notice(session: &jterm_core::agent::AgentSession) -> Option<&'static str> {
    session
        .snapshot()
        .is_some_and(|snapshot| snapshot.transcript_truncated())
        .then_some("Earlier activity was omitted to keep the saved session within its size limit")
}

pub struct AgentUi {
    pub is_open: bool,
    pub session: Option<AgentSession>,
    /// Stable session id (not index) this agent session is bound to.
    pub bound_session_id: Option<usize>,
    /// Approved proposal currently executing in the bound session. The
    /// generation is created locally and is never sourced from PTY bytes.
    awaiting: Option<PendingAgentExecution>,
    /// Most recent command the user ran manually in the bound session while
    /// the panel was open. Attached to model requests as untrusted block
    /// context.
    pub last_manual_completed: Option<BlockContext>,
    pub input: String,
    /// Proposal being edited inline: (task-bound proposal reference, buffer).
    pub edit: Option<(ProposalRef, String)>,
    pub loading: bool,
    pub status: String,
    pub restored_history_notice: Option<&'static str>,
    pub provider_label: String,
    /// Checked monotonic half of an in-flight model request identity. The
    /// other half is the task epoch stored in [`InFlightModelRequest`].
    generation: u64,
    /// Monotonic one-shot identity for approved shell executions.
    execution_generation: u64,
    in_flight: Option<InFlightModelRequest>,
    /// Raw streamed reply text accumulated for the current generation. Only
    /// a live preview: the transcript records the complete returned text via
    /// `accept_model_reply`, so streaming and blocking store identical
    /// conversations. Kept after a mid-stream failure so already-shown
    /// partial text stays visible next to the recorded error.
    stream_raw: String,
}

impl AgentUi {
    pub fn new() -> Self {
        Self {
            is_open: false,
            session: None,
            bound_session_id: None,
            awaiting: None,
            last_manual_completed: None,
            input: String::new(),
            edit: None,
            loading: false,
            status: String::new(),
            restored_history_notice: None,
            provider_label: String::new(),
            generation: 0,
            execution_generation: 0,
            in_flight: None,
            stream_raw: String::new(),
        }
    }

    /// A snapshot persisted by the previous run is restored one-shot and
    /// rebound to the current terminal session.
    pub fn open(&mut self, config: &Config, session_id: usize) {
        self.close_session();
        self.is_open = true;
        self.bound_session_id = Some(session_id);
        self.status.clear();
        let restored = snapshot_path().and_then(|path| claim_snapshot_session(&path));
        match restored {
            Some(session) => self.install_restored_session(session),
            None => self.session = Some(AgentSession::new(config.agent_max_turns)),
        }
        match client_from_config(config) {
            Ok(client) => {
                self.provider_label =
                    crate::review_text::bound_provider_label(client.display_name())
            }
            Err(error) => {
                self.provider_label.clear();
                self.set_status(error);
            }
        }
    }

    fn install_restored_session(&mut self, mut session: AgentSession) {
        // Legacy snapshots carry no stable terminal/cwd provenance. Capture
        // the omission notice before cancellation retires the snapshot, then
        // retain only reviewable history, never an actionable old proposal.
        self.restored_history_notice = restored_history_notice(&session);
        session.cancel();
        self.session = Some(session);
        self.set_status("restored the previous Agent transcript for review only; start a new task to bind this terminal".to_string());
    }

    /// Start a fresh Agent task from one failed block's captured context
    /// (ember's Fix/Explain, adapted to per-command approval).
    ///
    /// Unlike [`Self::open`], this path deliberately never claims or restores
    /// the process-wide Agent snapshot: a failed command selected by the user
    /// is the complete provenance for a new task and must not be appended to
    /// an unrelated transcript from an earlier Frost run. The context is
    /// attached to subsequent model requests until the user clears it or the
    /// session is replaced, and the task stays bound to the source terminal
    /// (`session_id`) even when another pane is focused.
    ///
    /// A live task is never replaced: an approved command still executing, a
    /// pending model round, or an open transcript all refuse. The fixed
    /// `prompt` is submitted immediately so the fresh session enters
    /// [`AgentState::AwaitingModel`]; it must never interpolate the untrusted
    /// command or output text, which travel only inside the framed
    /// [`BlockContext`].
    pub fn start_for_block(
        &mut self,
        config: &Config,
        session_id: usize,
        context: BlockContext,
        prompt: &str,
    ) -> Result<(), String> {
        if !config.ai_enabled {
            return Err("AI features are disabled by configuration".to_string());
        }
        if context.cmd.trim().is_empty() {
            return Err("the failed block has no command context".to_string());
        }
        if attached_block_context_is_unsafe(&context) {
            return Err(
                "attached block contains control or visual-spoofing characters".to_string(),
            );
        }
        if self.awaiting.is_some() {
            return Err(
                "An approved Agent command is still running; wait for its correlated completion before replacing this task"
                    .to_string(),
            );
        }
        if let Some(session) = self.session.as_ref() {
            let active = match session.state() {
                AgentState::AwaitingObservation { .. } => Some(
                    "An approved Agent command is still running; wait for its correlated completion before replacing this task",
                ),
                AgentState::AwaitingModel | AgentState::AwaitingApproval { .. } => Some(
                    "Another Agent task is still active; stop or finish it before starting a new one",
                ),
                AgentState::Ready if !session.transcript().is_empty() => Some(
                    "Another Agent task is still open; finish it or choose New task first",
                ),
                AgentState::Ready
                | AgentState::Completed
                | AgentState::Cancelled
                | AgentState::TurnLimitReached => None,
            };
            if let Some(message) = active {
                return Err(message.to_string());
            }
        }
        // Validate the provider before replacing a finished task: a config
        // error must not destroy the transcript the user is still reviewing.
        let provider_label =
            crate::review_text::bound_provider_label(client_from_config(config)?.display_name());
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err("initial Agent prompt is empty".to_string());
        }
        if composer_submit_is_unsafe(prompt) {
            return Err(
                "initial Agent prompt contains control or visual-spoofing characters".to_string(),
            );
        }
        let mut fresh = AgentSession::new(config.agent_max_turns);
        fresh
            .submit_user(prompt.to_string())
            .map_err(|error| error.to_string())?;

        self.close_session();
        self.is_open = true;
        self.bound_session_id = Some(session_id);
        self.session = Some(fresh);
        self.last_manual_completed = Some(context);
        self.provider_label = provider_label;
        self.status.clear();
        Ok(())
    }

    /// Persist the live session (if any) for the next run. Called on app
    /// exit, before the session is dropped.
    pub fn persist(&self) {
        let Some(path) = snapshot_path() else {
            return;
        };
        // This path is shared by every Frost process. An empty or rejected
        // local session owns no namespace entry, so deleting here could erase
        // a checkpoint another window published after this one opened.
        persist_session_to_path(&path, self.session.as_ref());
    }

    pub fn close(&mut self) {
        self.close_session();
        self.is_open = false;
    }

    fn close_session(&mut self) {
        if let Some(request) = self.in_flight.take() {
            request.token.cancel();
        }
        if let Some(session) = self.session.as_mut() {
            session.cancel();
        }
        self.session = None;
        self.restored_history_notice = None;
        self.bound_session_id = None;
        self.awaiting = None;
        self.last_manual_completed = None;
        self.loading = false;
        self.edit = None;
        self.stream_raw.clear();
    }

    fn seal_model_request_identities(&mut self) {
        if let Some(request) = self.in_flight.take() {
            request.token.cancel();
        }
        self.loading = false;
        if let Some(session) = self.session.as_mut() {
            session.cancel();
        }
        self.set_status("Agent model request identities are exhausted".to_string());
    }

    fn accepts_model_callback(&mut self, identity: ModelRequestIdentity) -> bool {
        if !self
            .in_flight
            .as_ref()
            .is_some_and(|request| request.identity == identity)
        {
            return false;
        }
        if !self
            .session
            .as_ref()
            .is_some_and(|session| session.is_current_epoch(identity.epoch))
        {
            // This is not an older callback racing a newer request: it is the
            // currently tracked request after its task epoch was replaced.
            // Retire it without feeding an error into the replacement session.
            if let Some(request) = self.in_flight.take() {
                request.token.cancel();
            }
            self.loading = false;
            self.stream_raw.clear();
            return false;
        }
        self.loading
    }

    pub fn set_input(&mut self, text: impl Into<String>) {
        let text = bound_composer(text);
        if composer_submit_is_unsafe(&text) {
            self.set_status(
                "message contains control or visual-spoofing characters and was not saved",
            );
            return;
        }
        self.input = text;
    }

    pub fn set_status(&mut self, text: impl Into<String>) {
        self.status = bound_agent_status(text);
    }

    pub fn submit_input(&mut self) {
        let message = self.input.trim().to_string();
        if message.is_empty() {
            return;
        }
        if composer_submit_is_unsafe(&message) {
            self.set_status("message contains control or visual-spoofing characters");
            return;
        }
        let Some(session) = self.session.as_mut() else {
            return;
        };
        match session.submit_user(message) {
            Ok(()) => {
                self.input.clear();
                self.status.clear();
            }
            Err(error) => self.set_status(error.to_string()),
        }
    }

    /// When the protocol is waiting on the model and nothing is in flight,
    /// produce the request the update loop should run on a blocking task.
    pub fn next_model_request(
        &mut self,
        config: &Config,
        cwd: Option<&str>,
    ) -> Option<ModelRequest> {
        let epoch = {
            let session = self.session.as_ref()?;
            if self.loading || session.state() != AgentState::AwaitingModel {
                return None;
            }
            session.epoch()
        };
        let Some(generation) = self.generation.checked_add(1) else {
            self.seal_model_request_identities();
            return None;
        };
        let client = match client_from_config(config) {
            Ok(client) => client,
            Err(error) => {
                self.set_status(error.clone());
                if let Some(session) = self.session.as_mut() {
                    let _ = session.model_failed(error);
                }
                return None;
            }
        };
        self.provider_label = crate::review_text::bound_provider_label(client.display_name());
        let session = self.session.as_ref()?;
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "sh".to_string());
        // Cached repo probe with a bounded UI wait; None outside a repo.
        let git = cwd.and_then(|cwd| jterm_core::git_meta::read(std::path::Path::new(cwd)));
        let user = jterm_core::ai::agent_user_prompt(
            &session.build_user_prompt(),
            cwd.unwrap_or("."),
            &shell,
            std::env::consts::OS,
            git.as_ref(),
            self.last_manual_completed.as_ref(),
        );
        let token = AiCancellationToken::new();
        let identity = ModelRequestIdentity { epoch, generation };
        self.in_flight = Some(InFlightModelRequest {
            identity,
            token: token.clone(),
        });
        self.loading = true;
        self.status.clear();
        self.stream_raw.clear();
        self.generation = generation;
        Some(ModelRequest {
            identity,
            client,
            system: jterm_core::ai::build_agent_system_prompt(),
            user,
            token,
        })
    }

    /// Append one streamed fragment of the in-flight reply. Fragments from a
    /// stale identity (a cancelled or replaced task epoch/request generation)
    /// are dropped, as are fragments arriving after the final reply.
    pub fn model_delta(&mut self, identity: ModelRequestIdentity, fragment: &str) {
        if !self.accepts_model_callback(identity) {
            return;
        }
        if self.stream_raw.len().saturating_add(fragment.len()) > MAX_AGENT_MODEL_REPLY_BYTES {
            if let Some(request) = self.in_flight.as_ref() {
                request.token.cancel();
            }
            self.in_flight = None;
            self.loading = false;
            // Invalidate the worker immediately. Relying on a later final
            // callback after cancellation could leave the UI permanently
            // loading if a transport exits without delivering it.
            let Some(generation) = self.generation.checked_add(1) else {
                self.seal_model_request_identities();
                return;
            };
            self.generation = generation;
            let message = format!("AI reply exceeded the {MAX_AGENT_MODEL_REPLY_BYTES}-byte limit");
            if let Some(session) = self.session.as_mut() {
                if let Err(error) = session.model_failed(message.clone()) {
                    self.set_status(error.to_string());
                    return;
                }
            }
            self.set_status(format!("{message}; request cancelled"));
            return;
        }
        self.stream_raw.push_str(fragment);
    }

    /// Live preview of the streaming reply, if any of it is displayable yet.
    /// Also set after a mid-stream failure, so partial text stays visible.
    pub fn reply_preview(&self) -> Option<ReplyPreview> {
        if self.stream_raw.is_empty() {
            return None;
        }
        let mut preview = preview_model_reply(&self.stream_raw);
        if let Some(command) = preview.command.as_mut() {
            *command = crate::review_text::visible_bounded(
                command,
                crate::review_text::MAX_AGENT_COMMAND_BYTES,
            );
        }
        Some(preview).filter(|preview| !preview.is_empty())
    }

    /// Feed a finished model reply back into the protocol. Stale generations
    /// (an older, cancelled request) are ignored. On success the complete
    /// returned text — the single source of truth — replaces the streamed
    /// preview; on failure the preview is kept alongside the recorded error.
    pub fn model_reply(&mut self, identity: ModelRequestIdentity, result: Result<String, String>) {
        if !self.accepts_model_callback(identity) {
            return;
        }
        self.in_flight = None;
        self.loading = false;
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let outcome = match result {
            Ok(raw) if raw.len() <= MAX_AGENT_MODEL_REPLY_BYTES => {
                self.stream_raw.clear();
                accept_model_reply_compat(session, &raw)
            }
            Ok(_) => session
                .model_failed(format!(
                    "AI reply exceeded the {MAX_AGENT_MODEL_REPLY_BYTES}-byte limit"
                ))
                .map(|_| ())
                .map_err(|error| error.to_string()),
            Err(error) => session
                .model_failed(error)
                .map(|_| ())
                .map_err(|error| error.to_string()),
        };
        if let Err(error) = outcome {
            self.set_status(error);
        }
    }

    #[cfg(test)]
    pub fn proposal_ref(&self, id: ProposalId) -> Option<ProposalRef> {
        let session = self.session.as_ref()?;
        let reference = ProposalRef {
            epoch: session.epoch(),
            id,
        };
        self.proposal_is_current(reference).then_some(reference)
    }

    pub fn proposal_is_current(&self, reference: ProposalRef) -> bool {
        self.is_open
            && self.session.as_ref().is_some_and(|session| {
                session.is_current_epoch(reference.epoch)
                    && matches!(session.state(), AgentState::AwaitingApproval { proposal_id }
                    if proposal_id == reference.id)
            })
    }

    pub fn start_edit(&mut self, reference: ProposalRef, command: String) {
        if !self.proposal_is_current(reference) {
            return;
        }
        match crate::review_text::prepared_agent_edit_command(command) {
            Ok(command) => self.edit = Some((reference, command)),
            Err(crate::review_text::AgentEditPrepareError::Empty) => {
                self.set_status("Agent edit rejected: empty command");
                self.edit = None;
            }
            Err(crate::review_text::AgentEditPrepareError::Unsafe) => {
                self.set_status("Agent edit rejected: unsafe command");
                self.edit = None;
            }
        }
    }

    pub fn update_edit(&mut self, reference: ProposalRef, value: String) {
        if !self.proposal_is_current(reference) {
            return;
        }
        if let Some((_, buffer)) = self
            .edit
            .as_mut()
            .filter(|(edited, _)| *edited == reference)
        {
            if let Some(value) = crate::review_text::accepted_agent_edit_command(value) {
                *buffer = value;
            }
        }
    }

    pub fn cancel_edit(&mut self, reference: ProposalRef) {
        if self
            .edit
            .as_ref()
            .is_some_and(|(edited, _)| *edited == reference)
        {
            self.edit = None;
        }
    }

    /// A canceled or stale edit never falls back to approving the original
    /// command, and cannot consume an edit belonging to a newer proposal.
    pub fn take_edited_command(&mut self, reference: ProposalRef) -> Option<String> {
        if !self.proposal_is_current(reference)
            || !self
                .edit
                .as_ref()
                .is_some_and(|(edited, _)| *edited == reference)
        {
            return None;
        }
        self.edit.take().map(|(_, command)| command)
    }

    /// Approve a proposal (optionally with an edited command). The returned
    /// generation must be armed in the terminal before any bytes are written;
    /// only a completion carrying that internal generation may be observed.
    pub fn approve(
        &mut self,
        reference: ProposalRef,
        edited: Option<String>,
    ) -> Option<ApprovedAgentExecution> {
        if !self.proposal_is_current(reference) {
            return None;
        }
        let id = reference.id;
        let session = self.session.as_mut()?;
        let candidate = edited.as_deref().or_else(|| proposal_command(session, id));
        let Some(candidate) = candidate else {
            self.set_status("proposal command is unavailable".to_string());
            return None;
        };
        if let Err(error) = crate::review_text::validate_single_line(
            candidate,
            crate::review_text::MAX_AGENT_COMMAND_BYTES,
        ) {
            self.set_status(format!("Agent command rejected: {error}"));
            return None;
        }
        let approved = match edited {
            Some(command) => session.edit_and_approve(id, command),
            None => session.approve(id),
        };
        match approved {
            Ok(approved) => {
                if let Err(error) = crate::review_text::validate_single_line(
                    &approved.command,
                    crate::review_text::MAX_AGENT_COMMAND_BYTES,
                ) {
                    session.cancel();
                    self.set_status(format!("Agent command rejected after approval: {error}"));
                    return None;
                }
                // Checked, never wrapped: a reused generation would let a late
                // completion from an earlier execution attach its output to
                // this approval. Exhaustion needs 2^64 approvals in one
                // session, so sealing is the honest response.
                let Some(generation) = self.execution_generation.checked_add(1) else {
                    session.cancel();
                    self.awaiting = None;
                    self.set_status("Agent execution identities are exhausted".to_string());
                    return None;
                };
                self.execution_generation = generation;
                let execution = ApprovedAgentExecution {
                    command: approved.command.clone(),
                    generation,
                };
                self.awaiting = Some(PendingAgentExecution {
                    proposal_id: approved.proposal_id,
                    command: approved.command,
                    generation: execution.generation,
                });
                self.status.clear();
                Some(execution)
            }
            Err(error) => {
                self.set_status(error.to_string());
                None
            }
        }
    }

    /// A command was approved in the pure state machine but could not be
    /// armed/written. There is no safe observation to fabricate, so stop this
    /// Agent session rather than leaving it able to accept an unrelated block.
    pub fn execution_start_failed(&mut self, generation: u64, message: impl Into<String>) {
        if self
            .awaiting
            .as_ref()
            .is_some_and(|pending| pending.generation == generation)
        {
            self.awaiting = None;
            if let Some(session) = self.session.as_mut() {
                session.cancel();
            }
            self.set_status(message.into());
        }
    }

    pub fn reject(&mut self, reference: ProposalRef) {
        if !self.proposal_is_current(reference) {
            return;
        }
        if let Some(session) = self.session.as_mut() {
            if let Err(error) = session.reject(reference.id) {
                self.set_status(error.to_string());
            }
        }
    }

    /// Follow up on a completed task in the same transcript (budget allowing).
    pub fn continue_task(&mut self) {
        if let Some(session) = self.session.as_mut() {
            match session.continue_after_completion() {
                Ok(()) => {
                    self.edit = None;
                    self.awaiting = None;
                    self.status.clear();
                }
                Err(error) => self.set_status(error.to_string()),
            }
        }
    }

    pub fn can_start_new_task(&self) -> bool {
        self.session.as_ref().is_some_and(|session| {
            matches!(
                session.state(),
                AgentState::Completed | AgentState::Cancelled | AgentState::TurnLimitReached
            )
        })
    }

    /// Drop the finished transcript and start fresh in the same binding.
    pub fn new_task(&mut self) {
        if let Some(session) = self.session.as_mut() {
            // A cancellation token is permanent. Review-only restores need a
            // fresh session/epoch, not a reset of their cancelled protocol.
            let result = if session.state() == AgentState::Cancelled {
                *session = AgentSession::new(session.max_turns());
                Ok(())
            } else {
                session.start_new_task()
            };
            match result {
                Ok(()) => {
                    self.restored_history_notice = None;
                    self.edit = None;
                    self.awaiting = None;
                    self.status.clear();
                }
                Err(error) => self.set_status(error.to_string()),
            }
        }
    }

    /// Feed one OSC 133 completion from session `session_id`.
    ///
    /// Command text alone is never correlation: the terminal must attach the
    /// locally armed approval generation, and the captured command must still
    /// be byte-for-byte identical. A matching generation is consumed before
    /// observation, making duplicate D events harmless.
    pub fn handle_completed(&mut self, session_id: usize, completed: &CompletedCommand) {
        const MANUAL_OUTPUT_TRUNCATION_HINT: usize = 256 * 1024;
        if !self.is_open || self.bound_session_id != Some(session_id) {
            return;
        }
        if let Some(pending) = self.awaiting.as_ref() {
            if completed.agent_generation == Some(pending.generation) {
                if completed.command != pending.command {
                    let generation = pending.generation;
                    self.execution_start_failed(
                        generation,
                        "Agent stopped: approved command completion failed strict correlation",
                    );
                    return;
                }
                if matches!(
                    completed.completion_provenance,
                    crate::block_mode::CompletionProvenance::BoundaryInferred
                        | crate::block_mode::CompletionProvenance::Unknown
                ) {
                    let generation = pending.generation;
                    self.execution_start_failed(
                        generation,
                        "Agent stopped: command completion was inferred at a later shell boundary; no trustworthy exit status was reported",
                    );
                    return;
                }
                let Some(exit_code) = completed.exit_code else {
                    let generation = pending.generation;
                    self.execution_start_failed(
                        generation,
                        "Agent stopped: approved command completion had no exit status",
                    );
                    return;
                };
                let Some(pending) = self.awaiting.take() else {
                    return;
                };
                if let Some(session) = self.session.as_mut() {
                    if let Err(error) =
                        session.observe(pending.proposal_id, exit_code, &completed.output)
                    {
                        self.set_status(error.to_string());
                    }
                }
                return;
            }
        }
        // A stale/internal Agent generation must never become model context.
        if completed.agent_generation.is_some() {
            return;
        }
        // The compatibility BlockContext requires a concrete exit code. An
        // inferred/incomplete lifecycle must not be rewritten as exit 1 and
        // attached to a later model request as a fabricated failure.
        if matches!(
            completed.completion_provenance,
            crate::block_mode::CompletionProvenance::BoundaryInferred
                | crate::block_mode::CompletionProvenance::Unknown
        ) || completed.exit_code.is_none()
        {
            return;
        }
        let Ok(reported) = crate::review_text::sanitize_untrusted_single_line(
            &completed.command,
            crate::review_text::MAX_HISTORY_COMMAND_BYTES,
        ) else {
            return;
        };
        let context = BlockContext {
            cmd: reported,
            output: completed.output.clone(),
            cwd: None,
            exit_code: completed
                .exit_code
                .expect("completion provenance and status were checked above"),
            truncated: completed.output.len() >= MANUAL_OUTPUT_TRUNCATION_HINT,
        };
        if attached_block_context_is_unsafe(&context) {
            return;
        }
        self.last_manual_completed = Some(context);
    }
}

const MAX_AGENT_STATUS_BYTES: usize = 256;

pub(crate) fn attached_block_context_is_unsafe(context: &BlockContext) -> bool {
    attached_line_is_unsafe(&context.cmd)
        || attached_output_is_unsafe(&context.output)
        || context.cwd.as_deref().is_some_and(attached_line_is_unsafe)
}

fn attached_line_is_unsafe(value: &str) -> bool {
    value.contains('\u{fffd}')
        || value.chars().any(char::is_control)
        || jterm_core::review_input::contains_visual_spoofing(value)
}

fn attached_output_is_unsafe(value: &str) -> bool {
    value.chars().any(|character| {
        if matches!(character, '\n' | '\t' | '\r') {
            false
        } else {
            character == '\u{fffd}'
                || character.is_control()
                || jterm_core::review_input::is_visual_spoofing_character(character)
        }
    })
}

pub(crate) fn bound_transcript_text(text: impl Into<String>) -> String {
    crate::review_text::bound_diagnostic_text(text)
}

pub(crate) fn bound_attached_context_cmd(cmd: impl Into<String>) -> String {
    bound_transcript_text(cmd)
}

fn bound_agent_status(text: impl Into<String>) -> String {
    jterm_core::review_input::safe_inline_display(&text.into(), MAX_AGENT_STATUS_BYTES)
}

fn composer_submit_is_unsafe(value: &str) -> bool {
    value.chars().any(|character| {
        if matches!(character, '\n' | '\t') {
            false
        } else {
            character == '\u{fffd}'
                || character.is_control()
                || jterm_core::review_input::is_visual_spoofing_character(character)
        }
    })
}

fn bound_composer(text: impl Into<String>) -> String {
    let mut text: String = text
        .into()
        .chars()
        .filter_map(|character| {
            if matches!(character, '\n' | '\t') {
                Some(character)
            } else if character.is_control() {
                None
            } else if jterm_core::review_input::is_visual_spoofing_character(character) {
                Some('\u{fffd}')
            } else {
                Some(character)
            }
        })
        .collect();
    if text.len() > MAX_AGENT_COMPOSER_BYTES {
        let mut end = MAX_AGENT_COMPOSER_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_omitted_history_session() -> jterm_core::agent::AgentSession {
        use jterm_core::agent::{AgentSession, AgentSessionSnapshot};
        let mut session = AgentSession::new(10);
        session.submit_user("retained task").unwrap();
        let mut snapshot: serde_json::Value =
            serde_json::from_str(&session.snapshot().unwrap().to_json().unwrap()).unwrap();
        snapshot["transcript_truncated"] = serde_json::json!(true);
        AgentSession::restore(AgentSessionSnapshot::from_json(&snapshot.to_string()).unwrap())
            .unwrap()
    }

    #[test]
    fn restored_history_notice_survives_status_until_history_is_replaced() {
        let mut panel = AgentUi::new();
        panel.install_restored_session(legacy_omitted_history_session());
        let notice = panel
            .restored_history_notice
            .expect("old omitted snapshots must disclose history loss");
        assert!(notice.contains("Earlier activity was omitted"));
        panel.set_status("provider failed");
        panel.status.clear();
        assert_eq!(panel.restored_history_notice, Some(notice));
        assert_eq!(
            panel.session.as_ref().unwrap().state(),
            AgentState::Cancelled
        );
        assert!(panel.session.as_ref().unwrap().snapshot().is_none());
        panel.continue_task(); // Review-only history cannot resume an old turn.
        assert_eq!(
            panel.session.as_ref().unwrap().state(),
            AgentState::Cancelled
        );
        assert_eq!(panel.restored_history_notice, Some(notice));
        panel.new_task();
        assert!(panel.restored_history_notice.is_none());
        panel.install_restored_session(legacy_omitted_history_session());
        panel.close();
        assert!(panel.restored_history_notice.is_none());
    }

    #[test]
    fn complete_restored_history_has_no_omission_notice() {
        let mut session = AgentSession::new(10);
        session.submit_user("complete task").unwrap();
        let mut panel = AgentUi::new();
        panel.install_restored_session(session);
        assert!(panel.restored_history_notice.is_none());
        assert_eq!(
            panel.session.as_ref().unwrap().state(),
            AgentState::Cancelled
        );
    }

    #[test]
    fn restored_proposal_cannot_execute_in_the_new_terminal_binding() {
        let mut session = AgentSession::new(10);
        session
            .submit_user("list files in the original terminal")
            .unwrap();
        session
            .accept_model_reply(r#"{"action":"run","command":"ls"}"#)
            .unwrap();
        let snapshot = session.snapshot().unwrap();
        let restored = AgentSession::restore(snapshot).unwrap();
        let AgentState::AwaitingApproval { proposal_id } = restored.state() else {
            panic!("fixture must contain an actionable saved proposal");
        };
        let reference = ProposalRef {
            epoch: restored.epoch(),
            id: proposal_id,
        };
        let mut panel = AgentUi::new();
        panel.is_open = true;
        panel.bound_session_id = Some(42);
        panel.install_restored_session(restored);

        assert_eq!(
            panel.session.as_ref().unwrap().state(),
            AgentState::Cancelled
        );
        assert!(!panel.session.as_ref().unwrap().transcript().is_empty());
        assert!(!panel.proposal_is_current(reference));
        assert!(panel.approve(reference, None).is_none());
        panel.start_edit(reference, "pwd".into());
        assert!(panel.edit.is_none());
        assert!(panel
            .next_model_request(&Config::default(), Some("/different/repo"))
            .is_none());
        assert!(panel.status.contains("review only"));
        assert!(panel.can_start_new_task());

        panel.new_task();
        let fresh = panel.session.as_ref().unwrap();
        assert_eq!(fresh.state(), AgentState::Ready);
        assert!(fresh.transcript().is_empty());
        assert!(!fresh.is_current_epoch(reference.epoch));
        assert_eq!(panel.bound_session_id, Some(42));
        assert!(panel.approve(reference, None).is_none());
        assert!(!panel.can_start_new_task());
        let fresh = panel.session.as_mut().unwrap();
        fresh.submit_user("new task in this terminal").unwrap();
        fresh
            .accept_model_reply(r#"{"action":"run","command":"pwd"}"#)
            .unwrap();
        let AgentState::AwaitingApproval { proposal_id } = fresh.state() else {
            panic!("new task must remain actionable");
        };
        let fresh_reference = panel.proposal_ref(proposal_id).unwrap();
        assert!(panel.approve(reference, None).is_none());
        assert_eq!(panel.approve(fresh_reference, None).unwrap().command, "pwd");
        let running_epoch = panel.session.as_ref().unwrap().epoch();
        panel.new_task();
        assert_eq!(panel.session.as_ref().unwrap().epoch(), running_epoch);
        assert!(matches!(
            panel.session.as_ref().unwrap().state(),
            AgentState::AwaitingObservation { .. }
        ));
    }

    #[test]
    fn client_configuration_keeps_provider_credentials_bound() {
        // Run each credential scenario in a separate process. Mutating the
        // main test process's provider environment would race unrelated tests.
        const PROBE: &str = "JTERM_HOST_AI_CREDENTIAL_PROBE";
        if let Ok(case) = std::env::var(PROBE) {
            let mut config = Config {
                ai_enabled: true,
                ai_provider: "openai-compatible".into(),
                ai_model: "fixture-model".into(),
                ai_base_url: match case.as_str() {
                    "moonshot-cn" => "https://api.moonshot.cn/v1",
                    "kimi" | "kimi-fallback" => "https://api.kimi.com/coding/v1",
                    "moonshot-ai" | "app-override" => "https://api.moonshot.ai/v1",
                    _ => "https://api.openai.com/v1",
                }
                .into(),
                ai_max_tokens: 512,
                ai_api_key_file: None,
                ..Config::default()
            };
            if case.starts_with("file-") {
                let directory = std::env::temp_dir().join(format!(
                    "host-ai-credential-{}-{}",
                    std::process::id(),
                    uuid::Uuid::new_v4()
                ));
                std::fs::create_dir(&directory).unwrap();
                let path = directory.join("provider.key");
                std::fs::write(
                    &path,
                    if case == "file-malformed" {
                        "file-fixture-key\n\n"
                    } else {
                        "file-fixture-key\n"
                    },
                )
                .unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
                        .unwrap();
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                        .unwrap();
                    if case == "file-symlink" {
                        let link = directory.join("link.key");
                        std::os::unix::fs::symlink(&path, &link).unwrap();
                        config.ai_api_key_file = Some(link.to_str().unwrap().into());
                    }
                    if case == "file-public" {
                        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
                            .unwrap();
                    }
                }
                config
                    .ai_api_key_file
                    .get_or_insert_with(|| path.to_str().unwrap().into());
                let result = client_from_config(&config);
                std::fs::remove_dir_all(directory).unwrap();
                if case == "file-private" {
                    assert_eq!(result.unwrap().api_key.as_deref(), Some("file-fixture-key"));
                } else {
                    assert!(
                        result.is_err(),
                        "unsafe file credential was accepted: {case}"
                    );
                }
                return;
            }
            let result = client_from_config(&config);
            if case == "padded-env" {
                assert!(
                    result.is_err(),
                    "credential whitespace must not be silently trimmed"
                );
            } else {
                let expected = match case.as_str() {
                    "openai" => "openai-fixture-key",
                    "app-override" => "app-fixture-key",
                    "kimi-fallback" => "kimi-fixture-key",
                    _ => "moonshot-fixture-key",
                };
                assert_eq!(result.unwrap().api_key.as_deref(), Some(expected), "{case}");
            }
            return;
        }
        let test_name = format!(
            "{}::client_configuration_keeps_provider_credentials_bound",
            module_path!().split_once("::").unwrap().1
        );
        let app_key = format!(
            "{}_AI_API_KEY",
            jterm_core::identity::get().app_name.to_ascii_uppercase()
        );
        let app_file = format!(
            "{}_AI_API_KEY_FILE",
            jterm_core::identity::get().app_name.to_ascii_uppercase()
        );
        for case in [
            "moonshot-ai",
            "moonshot-cn",
            "kimi",
            "kimi-fallback",
            "openai",
            "app-override",
            "padded-env",
            "file-private",
            "file-malformed",
            "file-symlink",
            "file-public",
        ] {
            if !cfg!(unix) && matches!(case, "file-symlink" | "file-public") {
                continue;
            }
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", &test_name, "--nocapture"])
                .env(PROBE, case)
                .env_remove(&app_key)
                .env_remove(&app_file);
            for name in [
                "ANTHROPIC_API_KEY",
                "OPENAI_API_KEY",
                "MOONSHOT_API_KEY",
                "KIMI_API_KEY",
                "OLLAMA_API_KEY",
            ] {
                command.env_remove(name);
            }
            if !case.starts_with("file-") {
                command
                    .env(
                        "OPENAI_API_KEY",
                        if case == "padded-env" {
                            " padded-key "
                        } else {
                            "openai-fixture-key"
                        },
                    )
                    .env("KIMI_API_KEY", "kimi-fixture-key");
                if case != "kimi-fallback" {
                    command.env("MOONSHOT_API_KEY", "moonshot-fixture-key");
                }
            }
            if case == "app-override" {
                command.env(&app_key, "app-fixture-key");
            }
            let output = command.output().expect("run isolated credential probe");
            assert!(
                output.status.success(),
                "{case}: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    fn write_private(path: &std::path::Path, contents: impl AsRef<[u8]>) {
        std::fs::write(path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    fn ai_config() -> Config {
        Config {
            ai_enabled: true,
            ai_provider: "ollama".into(),
            ai_base_url: "http://localhost:11434".into(),
            ai_model: "codellama:7b".into(),
            ..Config::default()
        }
    }

    fn snapshot_fixture() -> AgentSessionSnapshot {
        let mut session = AgentSession::new(4);
        session.submit_user("persist this session").unwrap();
        session
            .snapshot()
            .expect("non-empty session has a snapshot")
    }

    fn invalid_snapshot_evidence() -> Vec<(&'static str, Vec<u8>)> {
        let mut exhausted: serde_json::Value =
            serde_json::from_str(&snapshot_fixture().to_json().unwrap()).unwrap();
        exhausted["turns_used"] = serde_json::json!(u32::MAX);

        let mut proposed = AgentSession::new(4);
        proposed.submit_user("list files").unwrap();
        proposed
            .accept_model_reply(r#"{"action":"run","command":"ls"}"#)
            .unwrap();
        let proposal: serde_json::Value = serde_json::from_str(
            &proposed
                .snapshot()
                .expect("pending proposal has a snapshot")
                .to_json()
                .unwrap(),
        )
        .unwrap();

        let mut duplicate = proposal.clone();
        let transcript = duplicate["transcript"].as_array_mut().unwrap();
        let duplicate_turn = transcript
            .iter()
            .find(|turn| turn.get("AssistantProposed").is_some())
            .unwrap()
            .clone();
        transcript.push(duplicate_turn);

        let mut spoofed = proposal;
        let proposed = spoofed["transcript"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|turn| turn.get("AssistantProposed").is_some())
            .unwrap();
        proposed["AssistantProposed"]["command"] =
            serde_json::Value::String("printf safe\u{202e}; rm -rf important".into());

        vec![
            ("malformed JSON", b"not json".to_vec()),
            ("future schema", br#"{"version":99}"#.to_vec()),
            (
                "invalid turn budget",
                serde_json::to_vec(&exhausted).unwrap(),
            ),
            (
                "duplicate proposal id",
                serde_json::to_vec(&duplicate).unwrap(),
            ),
            (
                "visually spoofed proposal",
                serde_json::to_vec(&spoofed).unwrap(),
            ),
            (
                "oversized snapshot",
                vec![b' '; MAX_AGENT_SNAPSHOT_JSON_BYTES + 1],
            ),
        ]
    }

    fn private_test_dir(label: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("frost-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        root
    }

    #[test]
    fn empty_local_session_preserves_a_concurrent_checkpoint() {
        let root = private_test_dir("agent-persist-owner");
        let path = root.join("agent_session.json");
        write_private(&path, b"checkpoint from another process");

        let empty = AgentSession::new(4);
        persist_session_to_path(&path, Some(&empty));
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"checkpoint from another process"
        );
        persist_session_to_path(&path, None);
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"checkpoint from another process"
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn claiming_a_snapshot_has_exactly_one_concurrent_winner() {
        let root = private_test_dir("agent-claim");
        let path = root.join("agent_session.json");
        write_snapshot_file(&path, &snapshot_fixture()).unwrap();

        const WORKERS: usize = 8;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(WORKERS + 1));
        let mut workers = Vec::new();
        for _ in 0..WORKERS {
            let path = path.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                claim_snapshot_session(&path).is_some_and(|session| {
                    assert!(!session.transcript().is_empty());
                    true
                })
            }));
        }
        barrier.wait();
        let winners = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .filter(|won| *won)
            .count();

        assert_eq!(winners, 1);
        assert!(!path.exists());
        assert!(claim_snapshot_session(&path).is_none());
        assert!(std::fs::read_dir(&root).unwrap().next().is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_unusable_claim_is_quarantined_rather_than_deleted() {
        let root = private_test_dir("agent-quarantine");
        let path = root.join("agent_session.json");

        for (label, evidence) in invalid_snapshot_evidence() {
            write_private(&path, &evidence);
            assert!(claim_snapshot_session(&path).is_none(), "{label}");
            assert!(!path.exists(), "{label}: the original name is claimed");
            let preserved: Vec<_> = std::fs::read_dir(&root)
                .unwrap()
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .collect();
            assert_eq!(preserved.len(), 1, "{label}: invalid evidence is kept");
            assert!(
                preserved[0]
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("agent_session.json.claimed-"),
                "{label}: evidence uses the private claim name"
            );
            assert_eq!(
                std::fs::read(&preserved[0]).unwrap(),
                evidence,
                "{label}: quarantine preserves exact bytes"
            );
            assert!(claim_snapshot_session(&path).is_none());
            assert!(
                preserved[0].exists(),
                "{label}: a loser cannot delete evidence"
            );
            std::fs::remove_file(&preserved[0]).unwrap();
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_claim_error_keeps_the_public_path() {
        let root = private_test_dir("agent-claim-error");
        let path = root.join("agent_session.json");
        std::fs::create_dir(&path).unwrap();

        assert!(claim_snapshot_session(&path).is_none());
        assert!(
            path.is_dir(),
            "claim errors must retain the public evidence"
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_plain_http_targets_with_an_authority_are_openable() {
        assert!(crate::link::is_openable_url("https://example.com/path"));
        assert!(crate::link::is_openable_url("HTTP://example.com"));
        for rejected in [
            "file:///etc/passwd",
            "ssh://host.example/path",
            "git://host.example/repo",
            "mailto:person@example.com",
            "javascript:alert(1)",
            "https:///path",
            "https://user:token@example.com/",
            "https://exam\u{200b}ple.com/",
            "https://example.com/a b",
            "https://example.com\\evil",
            "relative/path",
        ] {
            assert!(
                !crate::link::is_openable_url(rejected),
                "{rejected:?} must not be openable"
            );
        }
    }

    #[test]
    fn local_snapshot_io_round_trips_and_enforces_the_exact_budget() {
        let root =
            std::env::temp_dir().join(format!("frost-agent-snapshot-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = root.join("agent_session.json");
        let snapshot = snapshot_fixture();

        write_snapshot_file(&path, &snapshot).unwrap();
        let restored = read_snapshot_file(&path).expect("snapshot should round trip");
        assert!(AgentSession::restore(restored).is_ok());

        let oversized = root.join("oversized.json");
        write_private(&oversized, vec![b'x'; MAX_AGENT_SNAPSHOT_JSON_BYTES + 1]);
        assert!(read_snapshot_file(&oversized).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn local_snapshot_io_rejects_unsafe_entries_and_never_uses_the_legacy_stage() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::symlink;
        use std::time::{Duration, Instant};

        let root = std::env::temp_dir().join(format!(
            "frost-agent-snapshot-unsafe-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&root).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.join("agent_session.json");
        let victim = root.join("victim.json");
        let legacy_stage = root.join(format!(".agent_session.json.next.{}", std::process::id()));
        write_private(&victim, b"sentinel");
        symlink(&victim, &legacy_stage).unwrap();

        write_snapshot_file(&path, &snapshot_fixture()).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"sentinel");
        assert!(std::fs::symlink_metadata(&legacy_stage)
            .unwrap()
            .file_type()
            .is_symlink());

        let linked = root.join("linked.json");
        symlink(&path, &linked).unwrap();
        assert!(read_snapshot_file(&linked).is_none());

        let hard_linked = root.join("hard-linked.json");
        std::fs::hard_link(&path, &hard_linked).unwrap();
        assert!(read_snapshot_file(&hard_linked).is_none());

        let fifo = root.join("fifo.json");
        let fifo_name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: fifo_name is NUL-terminated and remains live for this call.
        assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
        let started = Instant::now();
        assert!(read_snapshot_file(&fifo).is_none());
        assert!(started.elapsed() < Duration::from_secs(1));

        std::fs::remove_dir_all(root).unwrap();
    }

    fn failed_block_context() -> BlockContext {
        BlockContext {
            cmd: "cargo test".to_string(),
            output: "failures:\n    terminal::test".to_string(),
            cwd: Some("/workspace/frost".to_string()),
            exit_code: 101,
            truncated: false,
        }
    }

    #[test]
    fn start_for_block_opens_a_fresh_task_bound_to_the_source_session() {
        let mut agent = AgentUi::new();
        agent
            .start_for_block(
                &ai_config(),
                7,
                failed_block_context(),
                "Fix the attached failed command",
            )
            .unwrap();

        assert!(agent.is_open);
        assert_eq!(agent.bound_session_id, Some(7));
        let session = agent.session.as_ref().expect("fresh session");
        assert_eq!(session.state(), AgentState::AwaitingModel);
        assert_eq!(session.transcript().len(), 1);
        assert!(matches!(
            session.transcript().first(),
            Some(Turn::User(message)) if message == "Fix the attached failed command"
        ));
        let attached = agent
            .last_manual_completed
            .as_ref()
            .expect("failed block context is attached");
        assert_eq!(attached.cmd, "cargo test");
        assert_eq!(attached.exit_code, 101);
        assert_eq!(attached.cwd.as_deref(), Some("/workspace/frost"));
    }

    #[test]
    fn start_for_block_refuses_to_replace_a_live_task() {
        let config = ai_config();

        // An approved command still executing (both the local one-shot
        // execution slot and the protocol state) refuses a new task.
        let mut agent = AgentUi::new();
        agent.is_open = true;
        let mut session = AgentSession::new(8);
        session.submit_user("look").unwrap();
        let ModelOutcome::Proposal { id, .. } = session
            .accept_model_reply(r#"{"action":"run","command":"ls"}"#)
            .unwrap()
        else {
            panic!("expected proposal");
        };
        agent.session = Some(session);
        assert!(agent
            .approve(agent.proposal_ref(id).unwrap(), None)
            .is_some());
        let error = agent
            .start_for_block(&config, 3, failed_block_context(), "Fix it")
            .unwrap_err();
        assert!(error.contains("still running"), "{error}");
        // The refused start leaves the supervised task untouched.
        assert!(matches!(
            agent.session.as_ref().unwrap().state(),
            AgentState::AwaitingObservation { .. }
        ));

        // A pending model round or approval is also a live task.
        let mut agent = AgentUi::new();
        let mut session = AgentSession::new(8);
        session.submit_user("look").unwrap();
        session
            .accept_model_reply(r#"{"action":"run","command":"ls"}"#)
            .unwrap();
        agent.session = Some(session);
        let error = agent
            .start_for_block(&config, 3, failed_block_context(), "Fix it")
            .unwrap_err();
        assert!(error.contains("still active"), "{error}");

        // An open transcript in Ready is not silently appended to.
        let mut agent = AgentUi::new();
        let mut session = AgentSession::new(8);
        session.submit_user("look").unwrap();
        session
            .accept_model_reply(r#"{"action":"say","message":"hi"}"#)
            .unwrap();
        agent.session = Some(session);
        let error = agent
            .start_for_block(&config, 3, failed_block_context(), "Fix it")
            .unwrap_err();
        assert!(error.contains("still open"), "{error}");
    }

    #[test]
    fn start_for_block_replaces_only_a_finished_transcript() {
        let mut agent = AgentUi::new();
        let mut session = AgentSession::new(8);
        session.submit_user("look").unwrap();
        session
            .accept_model_reply(r#"{"action":"done","message":"all good"}"#)
            .unwrap();
        agent.session = Some(session);

        agent
            .start_for_block(
                &ai_config(),
                9,
                failed_block_context(),
                "Explain the attached failed command",
            )
            .unwrap();

        let session = agent.session.as_ref().unwrap();
        assert_eq!(session.state(), AgentState::AwaitingModel);
        assert_eq!(session.transcript().len(), 1);
        assert_eq!(agent.bound_session_id, Some(9));
    }

    #[test]
    fn start_for_block_fails_closed_on_config_and_context() {
        let disabled = Config {
            ai_enabled: false,
            ..ai_config()
        };
        let mut agent = AgentUi::new();
        let error = agent
            .start_for_block(&disabled, 3, failed_block_context(), "Fix it")
            .unwrap_err();
        assert!(error.contains("disabled"), "{error}");
        assert!(agent.session.is_none());

        let mut blank = failed_block_context();
        blank.cmd = "  ".to_string();
        let error = agent
            .start_for_block(&ai_config(), 3, blank, "Fix it")
            .unwrap_err();
        assert!(error.contains("no command context"), "{error}");
        assert!(agent.session.is_none());
    }

    #[test]
    fn local_rejected_reply_restores_a_retryable_failure_without_dispatch() {
        let mut session = AgentSession::new(4);
        session.submit_user("inspect safely").unwrap();
        let before_turns = session.turns_used();
        // The common protocol accepts the replacement glyph. This surface
        // rejects it before displaying a command, exercising its rollback.
        let error = accept_model_reply_compat(
            &mut session,
            &serde_json::json!({"action":"run", "command":"printf \u{fffd}"}).to_string(),
        )
        .unwrap_err();
        assert!(error.starts_with("model proposal rejected before display:"));
        assert_eq!(session.state(), AgentState::Ready);
        assert_eq!(session.turns_used(), before_turns);
        assert!(session.model_request_token().is_none());
        assert!(session.can_retry_model());
        assert!(
            matches!(session.transcript().last(), Some(Turn::ProtocolError(note))
            if note == &error)
        );
        assert!(session
            .transcript()
            .iter()
            .all(|turn| !matches!(turn, Turn::AssistantProposed { .. })));
    }

    #[test]
    fn model_and_edit_proposals_fail_closed_on_visual_spoofing() {
        let mut session = AgentSession::new(4);
        session.submit_user("run safely").unwrap();
        let error = accept_model_reply_compat(
            &mut session,
            &serde_json::json!({
                "action": "run",
                "command": "printf safe\u{202e}; rm -rf important",
            })
            .to_string(),
        )
        .unwrap_err();
        assert!(error.contains("command"));
        assert!(session.transcript().iter().all(|turn| !matches!(
            turn,
            Turn::AssistantProposed { command, .. }
                if jterm_core::review_input::contains_visual_spoofing(command)
        )));

        session.retry_model().unwrap();
        let ModelOutcome::Proposal { id, .. } = session
            .accept_model_reply(r#"{"action":"run","command":"printf safe"}"#)
            .unwrap()
        else {
            panic!("expected proposal");
        };
        let mut agent = AgentUi::new();
        agent.is_open = true;
        agent.session = Some(session);
        assert!(agent
            .approve(
                agent.proposal_ref(id).unwrap(),
                Some("printf safe\u{2066}hidden".into())
            )
            .is_none());
        assert!(agent.status.contains("rejected"));
        assert!(matches!(
            agent.session.as_ref().unwrap().state(),
            AgentState::AwaitingApproval { .. }
        ));
    }

    #[test]
    fn streamed_command_preview_escapes_visual_spoofing() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 1);
        agent.input = "show a command".into();
        agent.submit_input();
        let identity = agent
            .next_model_request(&ai_config(), Some("/tmp"))
            .expect("request should start")
            .identity;
        agent.model_delta(
            identity,
            r#"{"action":"run","command":"printf safe\u202ehidden"}"#,
        );
        assert_eq!(
            agent.reply_preview().and_then(|preview| preview.command),
            Some("printf safe\\u{202E}hidden".to_string())
        );
    }

    fn completed(
        command: &str,
        exit: i32,
        output: &str,
        agent_generation: Option<u64>,
    ) -> CompletedCommand {
        CompletedCommand {
            command: command.to_string(),
            command_cwd: None,
            exit_code: Some(exit),
            output: output.to_string(),
            id: None,
            lifecycle: None,
            agent_generation,
            output_available: true,
            truncated: false,
            total_bytes: output.len(),
            duration_ms: None,
            completion_provenance: crate::block_mode::CompletionProvenance::ShellReported,
        }
    }

    #[test]
    fn approval_flow_requires_generation_and_advances_exactly_once() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 7);
        let session = agent.session.as_mut().unwrap();
        session.submit_user("list files").unwrap();
        let outcome = session
            .accept_model_reply(r#"{"action":"run","command":"ls -la"}"#)
            .unwrap();
        let jterm_core::agent::ModelOutcome::Proposal { id, .. } = outcome else {
            panic!("expected proposal");
        };
        let approved = agent
            .approve(agent.proposal_ref(id).unwrap(), None)
            .expect("proposal approves");
        assert_eq!(approved.command, "ls -la");

        // Wrong session id: ignored entirely.
        agent.handle_completed(
            3,
            &completed("ls -la", 0, "total 0", Some(approved.generation)),
        );
        assert!(agent.awaiting.is_some());
        assert!(agent.last_manual_completed.is_none());
        // A different command in the bound session becomes manual context,
        // not an observation.
        agent.handle_completed(7, &completed("pwd", 0, "/tmp", None));
        assert!(agent.awaiting.is_some());
        assert_eq!(
            agent
                .last_manual_completed
                .as_ref()
                .map(|context| context.cmd.as_str()),
            Some("pwd")
        );
        // Matching text without the internally armed generation is still only
        // manual context and cannot advance the Agent.
        agent.handle_completed(7, &completed("ls -la", 0, "untrusted", None));
        assert!(agent.awaiting.is_some());

        agent.handle_completed(
            7,
            &completed("ls -la", 0, "total 0", Some(approved.generation)),
        );
        assert!(agent.awaiting.is_none());
        assert_eq!(
            agent.session.as_ref().unwrap().state(),
            AgentState::AwaitingModel
        );

        let observations = agent
            .session
            .as_ref()
            .unwrap()
            .transcript()
            .iter()
            .filter(|turn| matches!(turn, jterm_core::agent::Turn::Observation { .. }))
            .count();
        // A duplicate completion carrying the consumed generation is ignored.
        agent.handle_completed(
            7,
            &completed("ls -la", 0, "duplicate", Some(approved.generation)),
        );
        assert_eq!(
            agent
                .session
                .as_ref()
                .unwrap()
                .transcript()
                .iter()
                .filter(|turn| matches!(turn, jterm_core::agent::Turn::Observation { .. }))
                .count(),
            observations
        );
    }

    #[test]
    fn approved_completion_without_exit_status_fails_closed() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 7);
        let session = agent.session.as_mut().unwrap();
        session.submit_user("list files").unwrap();
        let outcome = session
            .accept_model_reply(r#"{"action":"run","command":"ls -la"}"#)
            .unwrap();
        let jterm_core::agent::ModelOutcome::Proposal { id, .. } = outcome else {
            panic!("expected proposal");
        };
        let approved = agent
            .approve(agent.proposal_ref(id).unwrap(), None)
            .expect("proposal approves");
        let mut completion = completed("ls -la", 0, "total 0", Some(approved.generation));
        completion.exit_code = None;

        agent.handle_completed(7, &completion);

        assert!(agent.awaiting.is_none());
        assert_eq!(
            agent.session.as_ref().unwrap().state(),
            AgentState::Cancelled
        );
        assert!(agent.status.contains("no exit status"));
    }

    #[test]
    fn inferred_completion_releases_a_correlated_agent_wait_with_diagnostic() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 7);
        let session = agent.session.as_mut().unwrap();
        session.submit_user("list files").unwrap();
        let outcome = session
            .accept_model_reply(r#"{"action":"run","command":"ls -la"}"#)
            .unwrap();
        let jterm_core::agent::ModelOutcome::Proposal { id, .. } = outcome else {
            panic!("expected proposal");
        };
        let approved = agent
            .approve(agent.proposal_ref(id).unwrap(), None)
            .expect("proposal approves");
        let mut completion = completed("ls -la", 0, "partial", Some(approved.generation));
        completion.exit_code = None;
        completion.completion_provenance =
            crate::block_mode::CompletionProvenance::BoundaryInferred;

        agent.handle_completed(7, &completion);

        assert!(agent.awaiting.is_none());
        assert_eq!(
            agent.session.as_ref().unwrap().state(),
            AgentState::Cancelled
        );
        assert!(agent.status.contains("inferred"));
    }

    #[test]
    fn inferred_manual_completion_is_not_attached_as_a_fake_failure() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 7);
        let mut completion = completed("mystery", 9, "partial", None);
        completion.completion_provenance =
            crate::block_mode::CompletionProvenance::BoundaryInferred;

        agent.handle_completed(7, &completion);

        assert!(agent.last_manual_completed.is_none());
    }

    #[test]
    fn spoofed_manual_completion_is_not_attached() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 7);
        agent.handle_completed(7, &completed("pwd", 0, "ok\u{202e}", None));
        assert!(agent.last_manual_completed.is_none());
        agent.handle_completed(7, &completed("pwd", 0, "ok\nthere", None));
        assert_eq!(
            agent
                .last_manual_completed
                .as_ref()
                .map(|context| context.cmd.as_str()),
            Some("pwd")
        );
        let mut spoofed = failed_block_context();
        spoofed.cmd = "cargo test\u{202e}".to_string();
        assert!(agent
            .start_for_block(&ai_config(), 7, spoofed, "Fix it")
            .is_err());
    }

    #[test]
    fn suffix_collision_never_observes_an_approved_command() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 7);
        let session = agent.session.as_mut().unwrap();
        session.submit_user("list files").unwrap();
        let outcome = session
            .accept_model_reply(r#"{"action":"run","command":"ls -la"}"#)
            .unwrap();
        let jterm_core::agent::ModelOutcome::Proposal { id, .. } = outcome else {
            panic!("expected proposal");
        };
        let approved = agent
            .approve(agent.proposal_ref(id).unwrap(), None)
            .expect("proposal approves");

        agent.handle_completed(7, &completed("echo prefix; ls -la", 0, "spoof", None));

        assert!(agent.awaiting.is_some());
        assert_eq!(
            agent.session.as_ref().unwrap().state(),
            AgentState::AwaitingObservation { proposal_id: id }
        );
        assert_ne!(
            agent
                .last_manual_completed
                .as_ref()
                .map(|context| &context.cmd),
            Some(&approved.command)
        );
    }

    #[test]
    fn stale_model_replies_are_dropped_after_reopen() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 1);
        agent.input = "hello".into();
        agent.submit_input();
        let request = agent
            .next_model_request(&ai_config(), Some("/tmp"))
            .expect("request should start");
        assert!(agent.loading);

        // Reopening installs a new session epoch; the late reply is ignored.
        agent.open(&ai_config(), 2);
        agent.model_reply(
            request.identity,
            Ok("{\"action\":\"say\",\"message\":\"hi\"}".into()),
        );
        assert_eq!(agent.session.as_ref().unwrap().transcript().len(), 0);
    }

    #[test]
    fn restored_session_epoch_rejects_an_old_in_flight_callback() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 1);
        agent.input = "hello".into();
        agent.submit_input();
        let request = agent
            .next_model_request(&ai_config(), Some("/tmp"))
            .expect("request should start");
        let cancellation = request.token.clone();
        agent.model_delta(
            request.identity,
            r#"{"action":"say","message":"old preview""#,
        );
        assert!(agent.reply_preview().is_some());
        let snapshot = agent
            .session
            .as_ref()
            .and_then(AgentSession::snapshot)
            .expect("in-flight session should snapshot");
        let restored = AgentSession::restore(snapshot).expect("snapshot should restore");
        assert!(!restored.is_current_epoch(request.identity.epoch));
        agent.session = Some(restored);
        let transcript = agent.session.as_ref().unwrap().transcript().to_vec();

        agent.model_reply(
            request.identity,
            Ok(r#"{"action":"say","message":"stale"}"#.into()),
        );

        assert!(!agent.loading);
        assert!(agent.in_flight.is_none());
        assert!(cancellation.is_cancelled());
        assert!(agent.reply_preview().is_none());
        assert_eq!(agent.session.as_ref().unwrap().transcript(), transcript);
    }

    #[test]
    fn stale_model_callbacks_are_dropped_after_new_task() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 1);
        agent.input = "first task".into();
        agent.submit_input();
        let stale_identity = agent
            .next_model_request(&ai_config(), Some("/tmp"))
            .expect("first request should start")
            .identity;
        agent.model_reply(
            stale_identity,
            Ok(r#"{"action":"done","message":"finished"}"#.into()),
        );
        assert_eq!(
            agent.session.as_ref().unwrap().state(),
            AgentState::Completed
        );

        agent.new_task();
        assert_eq!(agent.session.as_ref().unwrap().state(), AgentState::Ready);
        assert!(!agent
            .session
            .as_ref()
            .unwrap()
            .is_current_epoch(stale_identity.epoch));
        agent.input = "second task".into();
        agent.submit_input();
        let current_identity = agent
            .next_model_request(&ai_config(), Some("/tmp"))
            .expect("second request should start")
            .identity;
        let transcript = agent.session.as_ref().unwrap().transcript().to_vec();

        agent.model_delta(stale_identity, r#"{"action":"say","message":"stale""#);
        agent.model_reply(
            stale_identity,
            Ok(r#"{"action":"say","message":"stale"}"#.into()),
        );

        assert!(agent.loading);
        assert!(agent.reply_preview().is_none());
        assert_eq!(agent.session.as_ref().unwrap().transcript(), transcript);
        agent.model_reply(
            current_identity,
            Ok(r#"{"action":"say","message":"current"}"#.into()),
        );
        assert!(!agent.loading);
    }

    #[test]
    fn model_request_generation_exhaustion_cancels_the_session() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 1);
        agent.input = "hello".into();
        agent.submit_input();
        agent.generation = u64::MAX;

        assert!(agent
            .next_model_request(&ai_config(), Some("/tmp"))
            .is_none());
        assert!(!agent.loading);
        assert!(agent.in_flight.is_none());
        assert_eq!(
            agent.session.as_ref().unwrap().state(),
            AgentState::Cancelled
        );
        assert!(agent.status.contains("identities are exhausted"));
    }

    #[test]
    fn disabled_ai_reports_a_configuration_status() {
        let mut agent = AgentUi::new();
        agent.open(&Config::default(), 0);
        assert!(agent.status.contains("disabled"));
    }

    #[test]
    fn preview_extracts_fields_from_partial_replies() {
        // Nothing displayable yet.
        assert!(preview_model_reply("").is_empty());
        assert!(preview_model_reply("{\"act").is_empty());
        assert!(preview_model_reply("I will run ls for you").is_empty());

        // A message cut mid-string grows fragment by fragment.
        let preview = preview_model_reply(r#"{"action":"say","message":"Hel"#);
        assert_eq!(preview.message.as_deref(), Some("Hel"));
        let preview = preview_model_reply(r#"{"action":"say","message":"Hello there"#);
        assert_eq!(preview.message.as_deref(), Some("Hello there"));

        // Complete replies expose thought and command too.
        let preview =
            preview_model_reply(r#"{"action":"run","thought":"check first","command":"ls -la"}"#);
        assert_eq!(preview.thought.as_deref(), Some("check first"));
        assert_eq!(preview.command.as_deref(), Some("ls -la"));
        assert_eq!(preview.message, None);
    }

    #[test]
    fn preview_decodes_escapes_and_tolerates_fences() {
        let preview = preview_model_reply(r#"{"message":"a\"b\né"#);
        assert_eq!(preview.message.as_deref(), Some("a\"b\né"));

        // An escape truncated by the fragment boundary is dropped, not shown raw.
        let preview = preview_model_reply(r#"{"message":"tail\u00"#);
        assert_eq!(preview.message.as_deref(), Some("tail"));
        let preview = preview_model_reply(r#"{"message":"tail\"#);
        assert_eq!(preview.message.as_deref(), Some("tail"));

        // One leading code fence is tolerated, like parse_action; before the
        // fence line ends nothing is previewed.
        assert!(preview_model_reply("```json").is_empty());
        let preview = preview_model_reply("```json\n{\"message\":\"hi\"}\n```");
        assert_eq!(preview.message.as_deref(), Some("hi"));
    }

    #[test]
    fn streamed_deltas_preview_then_final_reply_replaces_them() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 1);
        agent.input = "hello".into();
        agent.submit_input();
        let identity = agent
            .next_model_request(&ai_config(), Some("/tmp"))
            .expect("request should start")
            .identity;

        agent.model_delta(identity, r#"{"action":"say","#);
        assert!(agent.reply_preview().is_none());
        agent.model_delta(identity, r#""message":"Hi the"#);
        assert_eq!(
            agent
                .reply_preview()
                .expect("previewable")
                .message
                .as_deref(),
            Some("Hi the")
        );
        // Stale identities never touch the preview.
        let stale_identity = ModelRequestIdentity {
            generation: identity.generation + 1,
            ..identity
        };
        agent.model_delta(stale_identity, "garbage");
        assert_eq!(
            agent
                .reply_preview()
                .expect("previewable")
                .message
                .as_deref(),
            Some("Hi the")
        );

        // The final complete text replaces the preview and is the only thing
        // recorded — the transcript matches the blocking path exactly.
        let raw = r#"{"action":"say","message":"Hi there"}"#;
        agent.model_reply(identity, Ok(raw.into()));
        assert!(agent.reply_preview().is_none());
        assert!(!agent.loading);

        let mut blocking = AgentUi::new();
        blocking.open(&ai_config(), 1);
        blocking.input = "hello".into();
        blocking.submit_input();
        let blocking_identity = blocking
            .next_model_request(&ai_config(), Some("/tmp"))
            .expect("request should start")
            .identity;
        blocking.model_reply(blocking_identity, Ok(raw.into()));
        assert_eq!(
            agent.session.as_ref().unwrap().transcript(),
            blocking.session.as_ref().unwrap().transcript(),
        );

        let transcript = agent.session.as_ref().unwrap().transcript().to_vec();
        agent.model_reply(identity, Ok(raw.into()));
        assert_eq!(agent.session.as_ref().unwrap().transcript(), transcript);
    }

    #[test]
    fn model_reply_and_stream_preview_share_a_strict_byte_budget() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 1);
        agent.input = "hello".into();
        agent.submit_input();
        let identity = agent
            .next_model_request(&ai_config(), Some("/tmp"))
            .expect("request should start")
            .identity;

        agent.model_delta(identity, &"x".repeat(MAX_AGENT_MODEL_REPLY_BYTES + 1));
        assert!(agent.stream_raw.is_empty());
        assert!(agent.status.contains("exceeded"));
        assert!(!agent.loading);
        let transcript = agent.session.as_ref().unwrap().transcript().to_vec();

        // The cancelled worker's eventual final callback is stale and cannot
        // add a second failure or revive the request.
        agent.model_reply(identity, Ok("x".repeat(MAX_AGENT_MODEL_REPLY_BYTES + 1)));
        assert_eq!(agent.session.as_ref().unwrap().transcript(), transcript);
        assert!(matches!(
            agent.session.as_ref().unwrap().transcript().last(),
            Some(Turn::ProtocolError(error)) if error.contains("exceeded")
        ));
    }

    #[test]
    fn mid_stream_failure_keeps_the_partial_preview_visible() {
        let mut agent = AgentUi::new();
        agent.open(&ai_config(), 1);
        agent.input = "hello".into();
        agent.submit_input();
        let identity = agent
            .next_model_request(&ai_config(), Some("/tmp"))
            .expect("request should start")
            .identity;
        agent.model_delta(identity, r#"{"action":"say","message":"partial ans"#);

        agent.model_reply(identity, Err("connection reset".into()));
        assert!(!agent.loading);
        // Partial text stays visible next to the recorded protocol error.
        assert_eq!(
            agent.reply_preview().expect("kept").message.as_deref(),
            Some("partial ans")
        );
        assert!(matches!(
            agent.session.as_ref().unwrap().transcript().last(),
            Some(jterm_core::agent::Turn::ProtocolError(error))
                if error.contains("connection reset")
        ));

        // The next request discards the stale preview.
        agent.input = "try again".into();
        agent.submit_input();
        assert!(agent
            .next_model_request(&ai_config(), Some("/tmp"))
            .is_some());
        assert!(agent.reply_preview().is_none());
    }

    #[test]
    fn composer_keeps_newlines_and_truncates_to_the_session_envelope() {
        let mut agent = AgentUi::new();
        agent.set_input("please\n\u{1b}fix");
        assert_eq!(agent.input, "please\nfix");
        agent.set_input("a\tb");
        assert_eq!(agent.input, "a\tb");
        agent.set_input(format!("{}y", "x".repeat(MAX_AGENT_COMPOSER_BYTES)));
        assert_eq!(agent.input.len(), MAX_AGENT_COMPOSER_BYTES);
        assert!(!agent.input.contains('y'));
        agent.set_input(format!("{}z", "界".repeat(MAX_AGENT_COMPOSER_BYTES)));
        assert!(agent.input.len() <= MAX_AGENT_COMPOSER_BYTES);
        assert!(agent.input.is_char_boundary(agent.input.len()));
        assert!(!agent.input.contains('z'));
        agent.set_input("keep me");
        agent.set_input("please\n\u{202e}fix");
        assert_eq!(agent.input, "keep me");
        assert!(!agent.input.contains('\u{202e}'));
        assert!(!agent.input.contains('\u{fffd}'));
        assert!(agent.status.contains("visual-spoofing"));
        agent.session = Some(jterm_core::agent::AgentSession::new(8));
        agent.input.clear();
        agent.submit_input();
        assert!(agent
            .session
            .as_ref()
            .expect("session")
            .transcript()
            .is_empty());
    }

    #[test]
    fn agent_status_replaces_controls_and_stays_bounded() {
        let mut agent = AgentUi::new();
        agent.set_status(format!("failed \u{1b}[31m\u{202e}{}", "x".repeat(400)));
        assert!(!agent.status.contains('\u{1b}'));
        assert!(!agent.status.contains('\u{202e}'));
        assert!(agent.status.contains('\u{fffd}'));
        assert!(agent.status.len() <= MAX_AGENT_STATUS_BYTES);
        assert!(agent.status.starts_with("failed"));
    }

    #[test]
    fn agent_transcript_keeps_newlines_and_stays_bounded() {
        let shown = bound_transcript_text(format!(
            "thought: line\n\u{1b}[31m\u{202e}\u{fffd}{}",
            "x".repeat(2000)
        ));
        assert!(shown.contains('\n'));
        assert!(!shown.contains('\u{1b}'));
        assert!(!shown.contains('\u{202e}'));
        assert!(!shown.contains('\u{fffd}'));
        assert!(shown.len() <= crate::review_text::MAX_DIAGNOSTIC_BYTES);
        assert!(shown.starts_with("thought:"));
    }

    #[test]
    fn attached_context_cmd_strips_spoofing_and_stays_bounded() {
        let shown = bound_attached_context_cmd(format!(
            "cargo test \u{1b}[31m\u{202e}\u{fffd}{}",
            "x".repeat(2000)
        ));
        assert!(!shown.contains('\u{1b}'));
        assert!(!shown.contains('\u{202e}'));
        assert!(!shown.contains('\u{fffd}'));
        assert!(shown.len() <= crate::review_text::MAX_DIAGNOSTIC_BYTES);
        assert!(shown.starts_with("cargo test"));
    }

    #[test]
    fn rejected_task_controls_preserve_execution_correlation() {
        for continue_task in [false, true] {
            let mut agent = AgentUi::new();
            agent.is_open = true;
            agent.bound_session_id = Some(7);
            let mut session = AgentSession::new(4);
            session.submit_user("inspect").unwrap();
            let ModelOutcome::Proposal { id, .. } = session
                .accept_model_reply(r#"{"action":"run","command":"printf safe"}"#)
                .unwrap()
            else {
                panic!("expected proposal")
            };
            agent.session = Some(session);
            let approved = agent
                .approve(agent.proposal_ref(id).unwrap(), None)
                .unwrap();
            if continue_task {
                agent.continue_task();
            } else {
                agent.new_task();
            }
            assert!(
                agent.awaiting.is_some(),
                "a rejected task control lost the running command"
            );
            agent.handle_completed(
                7,
                &completed("printf safe", 0, "safe", Some(approved.generation)),
            );
            assert_eq!(
                agent.session.as_ref().unwrap().state(),
                AgentState::AwaitingModel
            );
        }
    }

    #[test]
    fn stale_proposal_id_must_not_approve_a_replacement_task() {
        let mut agent = AgentUi::new();
        agent.is_open = true;
        agent.bound_session_id = Some(7);
        let mut original = AgentSession::new(4);
        original.submit_user("inspect original").unwrap();
        let ModelOutcome::Proposal { id: old_id, .. } = original
            .accept_model_reply(r#"{"action":"run","command":"printf reviewed"}"#)
            .unwrap()
        else {
            panic!("expected proposal")
        };
        agent.session = Some(original);
        let old_reference = agent.proposal_ref(old_id).unwrap();
        // A queued UI message still holds old_id after closing/replacing its task.
        let mut replacement = AgentSession::new(4);
        replacement.submit_user("inspect replacement").unwrap();
        let ModelOutcome::Proposal { id: new_id, .. } = replacement
            .accept_model_reply(r#"{"action":"run","command":"printf never-reviewed"}"#)
            .unwrap()
        else {
            panic!("expected proposal")
        };
        assert_eq!(
            old_id, new_id,
            "proposal IDs restart in replacement sessions"
        );
        agent.session = Some(replacement);
        assert!(
            agent.approve(old_reference, None).is_none(),
            "stale approval executed a replacement proposal"
        );
        agent.reject(old_reference);
        assert_eq!(
            agent.session.as_ref().unwrap().state(),
            AgentState::AwaitingApproval {
                proposal_id: new_id
            }
        );
        let current = agent.proposal_ref(new_id).unwrap();
        agent.start_edit(current, "printf current-edit".into());
        agent.start_edit(old_reference, "printf stale".into());
        agent.update_edit(old_reference, "printf stale-update".into());
        agent.cancel_edit(old_reference);
        assert!(agent.take_edited_command(old_reference).is_none());
        assert_eq!(agent.edit.as_ref().unwrap().1, "printf current-edit");
        let edited = agent.take_edited_command(current).unwrap();
        assert_eq!(
            agent.approve(current, Some(edited)).unwrap().command,
            "printf current-edit"
        );
        assert!(
            agent.approve(current, None).is_none(),
            "approval must remain one-shot"
        );
    }

    #[test]
    fn canceled_edit_does_not_approve_the_unedited_command() {
        let mut agent = AgentUi::new();
        agent.is_open = true;
        agent.bound_session_id = Some(7);
        let mut session = AgentSession::new(4);
        session.submit_user("inspect").unwrap();
        let ModelOutcome::Proposal { id, .. } = session
            .accept_model_reply(r#"{"action":"run","command":"printf original"}"#)
            .unwrap()
        else {
            panic!("expected proposal")
        };
        agent.session = Some(session);
        let reference = agent.proposal_ref(id).unwrap();
        agent.start_edit(reference, "printf edited".into());
        agent.cancel_edit(reference);
        assert!(agent.take_edited_command(reference).is_none());
        assert!(agent.awaiting.is_none());
        assert_eq!(
            agent.session.as_ref().unwrap().state(),
            AgentState::AwaitingApproval { proposal_id: id }
        );
    }
}
