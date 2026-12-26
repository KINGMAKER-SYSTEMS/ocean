use super::*;
use ocean_agent_sdk::turn_notes;
use ocean_core::{clients::ClientProfile, wake, ContextBreakdown, SessionGoal, SessionId};
use ocean_core::{CONTINUATION_IN_FULL, CONTINUATION_MARKER};
use ocean_protocol::call_tool::with_targets;
use ocean_runtime::context_checkpoint::COMPACTED_NOTICE;
use std::io::{Read, Write};

mod autotitle;
mod edits;
mod goal;
mod index;
mod native_steps;
mod notices;
mod saved_job;
mod search;
mod undone;
mod unsaved;
mod window;
pub(crate) use autotitle::{TitleCall, Titles};
pub(crate) use edits::{successful_calls, written_by, EditRecord};
pub use edits::{FileEdits, SessionWork};
pub use goal::{SessionGoalError, SESSION_GOAL_MAX_BYTES};
pub(crate) use index::SessionIndex;
pub use index::{BadEnding, SessionOverview};
pub use saved_job::SavedJob;
pub(crate) use undone::undone_files_in;
pub(crate) use unsaved::{Unsaved, UnsavedTurn};
pub(crate) use window::session_window;
pub use window::SessionWindow;

/// Provenance of [`Session::title`].
///
/// Serializes as `"auto"` or `"user"`. Legacy sessions that carry a persisted
/// `title` without `title_source` deserialize as `Some(TitleSource::User)` so
/// automatic titling never overwrites an existing label; sessions without a
/// title stay `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TitleSource {
    Auto,
    User,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "SessionWire")]
pub struct Session {
    pub id: SessionId,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub model: String,
    pub provider: String,
    /// Monotonic model-config authority. Legacy session files deserialize at 0.
    #[serde(default)]
    pub config_revision: u64,
    pub messages: Vec<Message>,
    /// What the model does not read of `messages`. Every turn adds it, because
    /// earlier versions keep all rows only of a session that has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) context_history: Option<ocean_runtime::context_checkpoint::ContextHistory>,
    /// Workspace anchor — git toplevel if the cwd is inside a repo,
    /// else the cwd itself. Used to bucket sessions per project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    /// The cwd this session was started in. May differ from
    /// `workspace_root` if cwd was inside a subdirectory of a repo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Git branch captured at session creation, when in a repo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    /// Git short-commit captured at session creation, when in a repo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
    /// The client this session belongs to: the last `client_type` that could
    /// name it ([`clients::chat_client`]). Lets the runtime detect a
    /// surface switch between turns (Fix 3) and run a wake with the text and
    /// tools of the chat it arrives in. Old session files predate this
    /// field and deserialize as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_type: Option<String>,
    /// Which text about its client the prompt of the most recent turn held.
    /// `None` when it held none, and in files older than this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) client_profile: Option<ClientProfile>,
    /// Human-facing session label, captured from the ORIGINAL user prompt of the
    /// first turn — BEFORE any turn-prep composition (the surface flag, room /
    /// operator guidance, folder-as-agent instructions, the Longhouse advisory
    /// block, browser context). Set once on the first user turn and never
    /// overwritten, so the switcher label stays the user's own words even though
    /// the persisted first message carries the fully-composed prompt the model
    /// saw. `None` on legacy files (predate this field) and on turns whose caller
    /// supplied no display title; for those the read side derives and cleans the
    /// label from the first user message. See [`session_display_title`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Provenance of [`Session::title`]: `auto` when derived from a turn prompt,
    /// `user` when set explicitly (or inferred on deserialize for legacy
    /// sessions that already have a non-empty `title`). `None` when the session
    /// has no title yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_source: Option<TitleSource>,
    /// How many of its two title calls this chat has had.
    #[serde(default)]
    pub(crate) title_calls: u8,
    /// The model that the operator asked for, when the turn went on with another
    /// one, before its first round or later. `None` when all of the turn ran on the
    /// requested model. `model`/`provider` remain the session's
    /// authoritative pin; `effective_model`/`effective_provider` hold what
    /// actually ran. Persisted so `GET /v1/sessions/{id}` can report the reroute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    /// Clamped reason for a recorded reroute (see [`Session::requested_model`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reroute_reason: Option<String>,
    /// The model that ACTUALLY ran on the most recent turn, recorded separately
    /// from the authoritative `model`/`provider` pin so a failover substitution
    /// is reportable without becoming the session's durable selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_model: Option<String>,
    /// The provider route that actually ran (see [`Session::effective_model`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_provider: Option<String>,
    /// `provider/model` of the last turn that finished. A turn whose provider
    /// stops goes on here first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) finished_route: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_error: Option<String>,
    /// Cumulative provider model rounds executed across this session. Never
    /// reduced by compaction.
    #[serde(default)]
    pub model_rounds: u32,
    /// Provider model rounds executed during the most recent turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_model_rounds: Option<u32>,
    /// What filled the model's window at the latest answer (`/context`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) context: Option<ContextBreakdown>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_turn: Option<ocean_core::DurableSessionTurn>,
    /// Restart continuation (#635) the startup sweep owes this session after
    /// settling an interrupted ordinary turn. Cleared when any successor turn
    /// is admitted or when the daemon declines to continue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending_continuation: Option<ocean_core::PendingContinuation>,
    /// The user's goal for this session (`/goal`). Daemons that predate it
    /// ignore the key and keep the rest of the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) goal: Option<SessionGoal>,
    /// The latest goal block sent to the model called a goal active. Lets the
    /// first turn after `/goal done` or `/goal clear` retract it once, even
    /// when compaction has folded that block into a summary.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) goal_in_context: bool,
    /// A Room has used this session. Never cleared: several people may post
    /// here, so it holds no goal. See [`Session::settle_room_use`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) room_session: bool,
    /// Older rows are gone from `messages`: earlier versions kept only the newest
    /// 200, or put a summary in the place of the others.
    #[serde(default)]
    pub(crate) rows_dropped: bool,
    /// The files its edit tools wrote, also in rows that are gone.
    #[serde(default)]
    pub(crate) edits: EditRecord,
    /// Files that an undo changed since the last turn. The next prompt names them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) undone: Vec<String>,
    /// Whether no request of this chat leaves its owner's own computers. `None` until
    /// a turn decides it, also after an Ocean without this field has saved the chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) local_only: Option<bool>,
    /// The one that the native CLI of the last turn can go on with. Every turn takes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) native_conversation: Option<ocean_protocol::NativeConversation>,
    /// What people were told between the messages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    notices: Vec<notices::Notice>,
}

/// Wire mirror of [`Session`] used for `#[serde(from = "SessionWire")]` so
/// every deserialization path applies the legacy `title_source` default:
/// a persisted non-empty `title` with no `title_source` reads as
/// `Some(TitleSource::User)`, while an untitled session leaves it `None`.
#[derive(Deserialize)]
struct SessionWire {
    id: SessionId,
    created_ms: i64,
    updated_ms: i64,
    model: String,
    provider: String,
    #[serde(default)]
    config_revision: u64,
    messages: Vec<Message>,
    #[serde(default)]
    context_history: Option<ocean_runtime::context_checkpoint::ContextHistory>,
    #[serde(default)]
    workspace_root: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    git_branch: Option<String>,
    #[serde(default)]
    git_commit: Option<String>,
    #[serde(default)]
    client_type: Option<String>,
    #[serde(default, deserialize_with = "read_stored")]
    client_profile: Option<ClientProfile>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    title_source: Option<TitleSource>,
    #[serde(default)]
    title_calls: u8,
    #[serde(default)]
    requested_model: Option<String>,
    #[serde(default)]
    reroute_reason: Option<String>,
    #[serde(default)]
    effective_model: Option<String>,
    #[serde(default)]
    effective_provider: Option<String>,
    #[serde(default)]
    finished_route: Option<String>,
    #[serde(default)]
    last_turn_status: Option<String>,
    #[serde(default)]
    last_turn_error: Option<String>,
    #[serde(default)]
    model_rounds: u32,
    #[serde(default)]
    last_turn_model_rounds: Option<u32>,
    #[serde(default, deserialize_with = "read_stored")]
    context: Option<ContextBreakdown>,
    #[serde(default)]
    durable_turn: Option<ocean_core::DurableSessionTurn>,
    #[serde(default)]
    pending_continuation: Option<ocean_core::PendingContinuation>,
    #[serde(default, deserialize_with = "read_stored")]
    goal: Option<SessionGoal>,
    #[serde(default)]
    goal_in_context: bool,
    #[serde(default)]
    room_session: bool,
    #[serde(default)]
    undone: Vec<String>,
    #[serde(default, deserialize_with = "read_stored")]
    notices: Option<Vec<notices::Notice>>,
    #[serde(default)]
    rows_dropped: bool,
    #[serde(default, deserialize_with = "read_stored")]
    edits: Option<EditRecord>,
    #[serde(default)]
    local_only: Option<bool>,
    #[serde(default, deserialize_with = "read_stored")]
    native_conversation: Option<ocean_protocol::NativeConversation>,
}

impl SessionWire {
    /// How many rows an ordinary session kept in versions without `rows_dropped`.
    const ROWS_KEPT_BEFORE: usize = 200;

    /// What `rows_dropped` would say in a session stored without it.
    fn lost_rows(&self) -> bool {
        match self.messages.first() {
            None => false,
            // It follows tool results, so no session begins with one.
            Some(message) if message.is_runtime_note() => true,
            Some(Message::User { content, .. }) => {
                content.first().and_then(Content::as_text) == Some(COMPACTED_NOTICE)
                    || self.context_history.is_none()
                        && self.messages.len() >= Self::ROWS_KEPT_BEFORE
            }
            Some(_) => true,
        }
    }
}

/// Read an optional field. One this daemon cannot read, such as a goal status
/// from a later version, is dropped: it must not cost the user the whole
/// session.
fn read_stored<'de, T, D>(stored: D) -> Result<Option<T>, D::Error>
where
    T: serde::de::DeserializeOwned,
    D: serde::Deserializer<'de>,
{
    let stored = Option::<Value>::deserialize(stored)?;
    Ok(stored.and_then(|field| {
        let field = serde_json::from_value(field).ok();
        if field.is_none() {
            tracing::warn!(
                field = std::any::type_name::<T>(),
                "ignoring a session field this daemon cannot read"
            );
        }
        field
    }))
}

impl From<SessionWire> for Session {
    fn from(raw: SessionWire) -> Self {
        let title_source = match raw.title_source {
            Some(source) => Some(source),
            None if raw.title.as_deref().is_some_and(|t| !t.trim().is_empty()) => {
                Some(TitleSource::User)
            }
            None => None,
        };
        // `edits` came with `rows_dropped`, and both are always written.
        let rows_dropped = match raw.edits {
            Some(_) => raw.rows_dropped,
            None => raw.lost_rows(),
        };
        let edits = raw.edits.unwrap_or_else(|| {
            let cwd = raw.cwd.as_ref().or(raw.workspace_root.as_ref());
            let cwd = cwd.map(Path::new).unwrap_or(Path::new(""));
            EditRecord::of_rows(&raw.messages, cwd, rows_dropped)
        });
        let mut session = Self {
            id: raw.id,
            created_ms: raw.created_ms,
            updated_ms: raw.updated_ms,
            model: raw.model,
            provider: raw.provider,
            config_revision: raw.config_revision,
            messages: raw.messages,
            context_history: raw.context_history,
            workspace_root: raw.workspace_root,
            cwd: raw.cwd,
            git_branch: raw.git_branch,
            git_commit: raw.git_commit,
            client_type: raw.client_type,
            client_profile: raw.client_profile,
            title: raw.title,
            title_source,
            title_calls: raw.title_calls,
            requested_model: raw.requested_model,
            reroute_reason: raw.reroute_reason,
            effective_model: raw.effective_model,
            effective_provider: raw.effective_provider,
            finished_route: raw.finished_route,
            last_turn_status: raw.last_turn_status,
            last_turn_error: raw.last_turn_error,
            model_rounds: raw.model_rounds,
            last_turn_model_rounds: raw.last_turn_model_rounds,
            context: raw.context,
            durable_turn: raw.durable_turn,
            pending_continuation: raw.pending_continuation,
            goal: raw.goal,
            goal_in_context: raw.goal_in_context,
            room_session: raw.room_session,
            rows_dropped,
            edits,
            undone: raw.undone,
            local_only: raw.local_only,
            native_conversation: raw.native_conversation,
            notices: raw.notices.unwrap_or_default(),
        };
        session.settle_room_use();
        session
    }
}

impl Session {
    /// Mint a session with a fresh random id. Only used by tests today
    /// (production always mints the id at the daemon layer and calls
    /// `new_with_route`), hence `cfg(test)` to keep the non-test build clean.
    #[cfg(test)]
    pub fn new(model: &Model) -> Self {
        Self::new_with_id(SessionId::new_v4(), model)
    }

    /// Test scaffolding constructor: pins the wire model's id and PROTOCOL
    /// provider. Production creation paths must NOT use this — they pin the
    /// selection ROUTE via [`Session::new_with_route`] (see the reroute/
    /// route-pin tests in ocean-agent). Kept `cfg(test)` for the same reason
    /// as [`Session::new`].
    #[cfg(test)]
    pub fn new_with_id(id: SessionId, model: &Model) -> Self {
        Self::new_with_route(id, model.id.clone(), model.provider.clone())
    }

    /// Mint a session whose inherited (revision-zero) pin is an explicit
    /// model/provider route pair rather than one derived from a protocol
    /// [`Model`]. Used when a rerouted turn creates the session: the pin must
    /// be the REQUESTED route (what selection would have run without
    /// failover), never the substitute that ran, so the next turn re-selects
    /// the primary once it recovers. Revision stays zero — the pin is
    /// inherited from the turn's request, not an explicit operator mutation
    /// (see [`Session::set_model`], the only revision-advancing writer).
    pub fn new_with_route(id: SessionId, model: String, provider: String) -> Self {
        let now = ocean_protocol::now_ms();
        Self {
            id,
            created_ms: now,
            updated_ms: now,
            model,
            provider,
            config_revision: 0,
            messages: Vec::new(),
            context_history: None,
            workspace_root: None,
            cwd: None,
            git_branch: None,
            git_commit: None,
            client_type: None,
            client_profile: None,
            title: None,
            title_source: None,
            title_calls: 0,
            requested_model: None,
            reroute_reason: None,
            effective_model: None,
            effective_provider: None,
            finished_route: None,
            last_turn_status: None,
            last_turn_error: None,
            model_rounds: 0,
            last_turn_model_rounds: None,
            context: None,
            durable_turn: None,
            pending_continuation: None,
            goal: None,
            goal_in_context: false,
            room_session: false,
            rows_dropped: false,
            edits: EditRecord::default(),
            undone: Vec::new(),
            local_only: None,
            native_conversation: None,
            notices: Vec::new(),
        }
    }

    /// Tag this session with workspace metadata derived from the caller's cwd.
    /// First bind is unconditional. On resume, rebinds when the incoming cwd
    /// resolves to a different workspace root — so `cd /project-b && ocean
    /// --resume <id>` picks up project-b's context instead of staying stale.
    pub fn bind_workspace(&mut self, cwd: &Path) {
        let new_root = workspace_root(cwd);
        let same_root = self
            .workspace_root
            .as_deref()
            .map(|r| Path::new(r) == new_root.as_path())
            .unwrap_or(false);
        self.cwd = Some(cwd.to_string_lossy().into_owned());
        if same_root {
            // Same project — keep the workspace root and git metadata, but
            // refresh the recorded cwd to the latest launch directory.
            return;
        }
        // Different project (or first bind) — write all fields unconditionally.
        self.workspace_root = Some(new_root.to_string_lossy().into_owned());
        let (branch, commit) = probe_git(cwd);
        self.git_branch = branch;
        self.git_commit = commit;
    }

    /// The line that tells the model where this turn works, or an empty string.
    /// Git is asked each time: another branch or commit in the same workspace
    /// does not change the record.
    pub(crate) fn workspace_line(&self) -> String {
        let (Some(cwd), Some(root)) = (&self.cwd, &self.workspace_root) else {
            return String::new();
        };
        if cwd.is_empty() {
            return String::new();
        }
        let (branch, commit) = probe_git(Path::new(cwd));
        turn_notes::workspace_line(
            Path::new(cwd),
            Path::new(root),
            branch.as_deref(),
            commit.as_deref(),
        )
    }

    /// The latest admitted turn's request is among `messages`. A turn is accepted
    /// once, and rows never move, so the first boundary stays.
    pub(crate) fn mark_request_accepted(&mut self) {
        if let Some(turn) = self.durable_turn.as_mut() {
            turn.accepted_user_boundary
                .get_or_insert(self.messages.len());
        }
        self.updated_ms = ocean_protocol::now_ms();
    }

    /// The rows after the accepted request of the latest turn start here.
    pub(crate) fn turn_start(&self) -> anyhow::Result<usize> {
        let turn = self.durable_turn.as_ref();
        turn.and_then(|turn| turn.accepted_user_boundary)
            .filter(|&start| start <= self.messages.len())
            .context("the session is missing its accepted user turn")
    }

    /// The messages the next request is built from: one message stands for those
    /// that a summary or a hide step covers.
    pub(crate) fn active_messages(&self) -> Vec<Message> {
        match &self.context_history {
            Some(history) => history.project(&self.messages),
            None => self.messages.clone(),
        }
    }

    #[cfg(test)]
    pub fn replace_messages(&mut self, messages: Vec<Message>) {
        self.messages = messages;
        self.updated_ms = ocean_protocol::now_ms();
    }

    /// Pin this session to a model + provider (session-config RPC v1). The pair
    /// always moves together — `provider` is derived from the model catalog by
    /// the caller, never trusted independently. It also takes the place of a model
    /// that the last turn chose for itself.
    pub fn set_model(&mut self, model: String, provider: String) {
        self.model = model;
        self.provider = provider;
        self.config_revision = self.config_revision.saturating_add(1);
        if let Some(turn) = self.durable_turn.as_mut() {
            turn.model = None;
        }
        self.updated_ms = ocean_protocol::now_ms();
    }

    /// Whether every request of this chat has to stay on its owner's computers.
    pub(crate) fn stays_local(&self) -> bool {
        self.local_only.unwrap_or_default()
    }

    /// Mint a continuation session from `parent`, preserving the parent's route,
    /// workspace/surface metadata, and display title + [`TitleSource`].
    pub fn new_continuation(id: SessionId, parent: &Session) -> Self {
        Self::new_continuation_with_route(id, parent.model.clone(), parent.provider.clone(), parent)
    }

    /// Mint a continuation session from `parent` with an explicit model/provider
    /// route, inheriting the parent's workspace/surface metadata and display
    /// title + [`TitleSource`].
    pub fn new_continuation_with_route(
        id: SessionId,
        model: String,
        provider: String,
        parent: &Session,
    ) -> Self {
        let mut session = Self::new_with_route(id, model, provider);
        session.workspace_root = parent.workspace_root.clone();
        session.cwd = parent.cwd.clone();
        session.git_branch = parent.git_branch.clone();
        session.git_commit = parent.git_commit.clone();
        session.client_type = parent.client_type.clone();
        session.local_only = parent.local_only;
        session.inherit_title_from(parent);
        session
    }

    /// Inherit the display title and [`TitleSource`] from a parent session.
    /// Never overwrites an existing [`TitleSource::User`] title on `self`.
    pub fn inherit_title_from(&mut self, parent: &Session) {
        if self.title_source == Some(TitleSource::User) {
            return;
        }
        if let Some(parent_title) = parent.title.as_deref() {
            let trimmed = parent_title.trim();
            if !trimmed.is_empty() {
                let cleaned = strip_continuation_preamble(trimmed).trim();
                if !cleaned.is_empty() {
                    self.title = Some(if cleaned.len() == trimmed.len() {
                        trimmed.to_string()
                    } else {
                        truncate_title(cleaned)
                    });
                    self.title_source = parent.title_source.or(Some(TitleSource::User));
                    self.title_calls = parent.title_calls;
                    return;
                }
            }
        }
        let derived = session_display_title(parent);
        if !derived.is_empty() {
            self.title = Some(derived);
            self.title_source = Some(TitleSource::Auto);
        }
    }

    /// Explicitly set a user-authored display title. Overwrites any previous
    /// title and marks [`Session::title_source`] as [`TitleSource::User`] so
    /// [`Self::ensure_title`] will never replace it. Blank input is ignored.
    pub fn set_user_title(&mut self, title: &str) {
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            self.title = Some(truncate_title(trimmed));
            self.title_source = Some(TitleSource::User);
            self.updated_ms = ocean_protocol::now_ms();
        }
    }

    /// Adopt `original` as the session's display [`Session::title`] if unset,
    /// stripping any leading continuation preamble (HTML comment blocks such as
    /// `<!--earlier-->` and `"This chat moved to a fresh session"` notices) and
    /// recording [`TitleSource::Auto`]. First write wins for auto titles, and a
    /// title whose [`Session::title_source`] is [`TitleSource::User`] is never
    /// overwritten. Blank or preamble-only input is ignored.
    pub fn ensure_title(&mut self, original: &str) {
        let is_named = self.title_source == Some(TitleSource::User) || self.title.is_some();
        if is_named || original.starts_with(wake::MARKER) {
            return;
        }
        let cleaned = strip_continuation_preamble(original);
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            self.title = Some(truncate_title(trimmed));
            self.title_source = Some(TitleSource::Auto);
        }
    }
}

const GIT_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Git metadata is best-effort. In particular, git can hang in getcwd when a
/// session's worktree has been deleted. Bound every probe and reap timed-out
/// children rather than retaining a daemon slot (and a git process) forever.
fn git_output(cwd: &Path, args: &[&str]) -> Option<String> {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(cwd).arg("rev-parse").args(args);
    git_output_with_timeout(&mut command, GIT_PROBE_TIMEOUT)
}

fn git_output_with_timeout(
    command: &mut std::process::Command,
    timeout: std::time::Duration,
) -> Option<String> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                // rev-parse emits only a single path/ref, well below pipe
                // capacity, and does not spawn descendants holding this pipe.
                let mut output = Vec::new();
                child.stdout.take()?.read_to_end(&mut output).ok()?;
                let output = String::from_utf8_lossy(&output);
                let output = output.trim();
                return (!output.is_empty()).then(|| output.to_owned());
            }
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                // Also clean up on wait errors. wait() reaps the killed child;
                // do not replace this with dropping Child, which leaves it alive.
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Resolve the workspace root for `cwd`. Tries `git rev-parse --show-toplevel`
/// first; falls back to cwd when git fails, is absent, or exceeds two seconds.
pub fn workspace_root(cwd: &Path) -> PathBuf {
    git_output(cwd, &["--show-toplevel"])
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.to_path_buf())
}

/// Encode a workspace path as a filesystem-safe slug. Leading slash
/// dropped, remaining slashes turned into dashes, then prefixed with a
/// leading dash so directory listings sort intuitively.
pub fn workspace_slug(root: &Path) -> String {
    let s = root.to_string_lossy();
    let trimmed = s.trim_start_matches('/');
    let slug: String = trimmed
        .chars()
        .map(|c| match c {
            '/' => '-',
            '\\' => '-',
            ':' => '-',
            ' ' => '-',
            c => c,
        })
        .collect();
    format!("-{slug}")
}

pub(crate) fn probe_git(cwd: &Path) -> (Option<String>, Option<String>) {
    let branch = git_output(cwd, &["--abbrev-ref", "HEAD"]).filter(|s| s != "HEAD");
    (branch, probe_commit(cwd))
}

pub(crate) fn probe_commit(cwd: &Path) -> Option<String> {
    git_output(cwd, &["--short", "HEAD"])
}

pub fn sessions_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("sessions")
}

/// Per-workspace bucket: `<config>/sessions/<workspace-slug>/`.
fn workspace_dir(config_dir: &Path, workspace_root: &str) -> PathBuf {
    sessions_dir(config_dir).join(workspace_slug(Path::new(workspace_root)))
}

/// Migrate any loose `sessions/<uuid>.json` files into
/// `sessions/legacy/<uuid>.json`. Idempotent — running twice is a
/// no-op once the loose files are gone. Failures here are best-effort;
/// we don't crash the daemon over a stuck migration.
pub fn migrate_legacy_sessions(config_dir: &Path) {
    let dir = sessions_dir(config_dir);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let legacy = dir.join("legacy");
    let mut made_dir = false;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if !made_dir {
            if std::fs::create_dir_all(&legacy).is_err() {
                return;
            }
            made_dir = true;
        }
        if let Some(name) = path.file_name() {
            // Publish without replacing collisions; recovery ranks both copies.
            if std::fs::hard_link(&path, legacy.join(name)).is_ok() {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// Env knob for the session-file TTL, in days. By default, and at `0`, a session
/// is never pruned. Read once per GC pass.
const SESSION_TTL_ENV: &str = "OCEAN_SESSION_TTL_DAYS";
const DEFAULT_SESSION_TTL_DAYS: u64 = 0;

/// Resolve the session-file TTL from `OCEAN_SESSION_TTL_DAYS` into the
/// `Option<Duration>` that [`session_file_gc`] consumes. Read ONCE here, off
/// the GC function itself, so the GC stays a pure function of its arguments
/// (no process-global env reads — that keeps its tests free of env races).
///
/// Semantics:
/// - unset / unparseable / `0` → `None` (pruning disabled)
/// - any other `n` → `Some(n days)`
///
/// Overflow safety (the OCEAN-211 bug): `days * 86_400` can overflow `u64`
/// for huge inputs — debug builds panicked at startup (GC runs in
/// `from_env`), release wrapped to a tiny TTL that would delete sessions the
/// operator meant to keep. See [`ttl_from_days`] for the overflow-safe
/// conversion.
pub(crate) fn ttl_from_env() -> Option<std::time::Duration> {
    ttl_from_days(ttl_days_from_env())
}

/// The raw day count from the env, before conversion. Split out so the
/// conversion logic (the overflow-prone part, [`ttl_from_days`]) is
/// unit-testable without touching the process-global env.
fn ttl_days_from_env() -> u64 {
    match std::env::var(SESSION_TTL_ENV) {
        Ok(v) => v.trim().parse().unwrap_or(DEFAULT_SESSION_TTL_DAYS),
        Err(_) => DEFAULT_SESSION_TTL_DAYS,
    }
}

/// Convert a TTL in days to a `Duration`, overflow-safely.
///
/// - `0` → `None` (pruning disabled).
/// - overflow on `days * 86_400` → SATURATE to `Duration::MAX`
///   ("never prune") rather than panicking (debug) or wrapping down to a
///   tiny TTL (release) that would delete sessions the operator meant to
///   keep. A TTL that large can't be exceeded by any real file age, so
///   nothing is pruned — the safe direction for an absurd input.
/// - otherwise → `Some(days as a Duration)`.
pub(crate) fn ttl_from_days(days: u64) -> Option<std::time::Duration> {
    if days == 0 {
        return None; // disabled
    }
    let ttl = days
        .checked_mul(24 * 60 * 60)
        .map_or(std::time::Duration::MAX, std::time::Duration::from_secs);
    Some(ttl)
}

/// Prune on-disk session files older than the configured TTL.
///
/// Off unless the operator sets a TTL: a chat is the user's. This is distinct
/// from OCEAN-182's in-memory per-session *lock* prune (that's the registry;
/// this is the files).
///
/// Age signal: file **mtime** via `metadata()`, not the persisted
/// `updated_ms`. mtime is cheaper (no read + JSON parse per file) and the
/// save path rewrites the file on every turn, so mtime tracks last-touch
/// faithfully. GC is opportunistic, but there's no reason to deserialize
/// thousands of files when a stat suffices.
///
/// Safety: a file whose mtime is older than the TTL cannot belong to an active
/// session — an in-flight turn rewrites the file on save, refreshing its mtime —
/// so the TTL gate alone protects live sessions. No need to consult the
/// in-memory session/lock map.
///
/// `ttl` is the resolved age threshold (`None` = pruning disabled / never
/// prune); the caller reads `OCEAN_SESSION_TTL_DAYS` once via [`ttl_from_env`]
/// and passes the result in. Keeping the env OUT of this function makes it a
/// pure function of its arguments — its tests pass an explicit `ttl` and
/// never mutate the process-global env, so they can't race each other
/// (OCEAN-211).
///
/// Returns the number of files pruned. Logs a single info summary when it
/// prunes anything; silent otherwise. Best-effort: I/O errors on individual
/// entries are skipped, never fatal — GC must never wedge startup.
pub fn session_file_gc(config_dir: &Path, ttl: Option<std::time::Duration>) -> usize {
    let Some(ttl) = ttl else {
        return 0; // disabled
    };
    let now = std::time::SystemTime::now();
    let root = sessions_dir(config_dir);

    let mut pruned = 0usize;
    let mut oldest_age: Option<std::time::Duration> = None;

    // Walk one level of workspace buckets plus any loose top-level files.
    let mut json_files: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Ok(bucket) = std::fs::read_dir(&path) {
                    for f in bucket.flatten() {
                        json_files.push(f.path());
                    }
                }
            } else {
                json_files.push(path);
            }
        }
    }

    for path in json_files {
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let Ok(mtime) = meta.modified() else {
            continue;
        };
        let Ok(age) = now.duration_since(mtime) else {
            continue; // mtime in the future — leave it alone
        };
        if age > ttl && std::fs::remove_file(&path).is_ok() {
            pruned += 1;
            if oldest_age.is_none_or(|o| age > o) {
                oldest_age = Some(age);
            }
        }
    }

    if pruned > 0 {
        let oldest_days = oldest_age
            .map(|d| d.as_secs() / (24 * 60 * 60))
            .unwrap_or(0);
        let ttl_days = ttl.as_secs() / (24 * 60 * 60);
        tracing::info!(
            pruned,
            oldest_age_days = oldest_days,
            ttl_days,
            "session_file_gc: pruned old session files"
        );
    }
    pruned
}

pub fn save(config_dir: &Path, session: &Session) -> anyhow::Result<PathBuf> {
    let dir = match session.workspace_root.as_deref() {
        Some(root) => workspace_dir(config_dir, root),
        None => sessions_dir(config_dir).join("legacy"),
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("mkdir {}", dir.display()))?;
    let path = dir.join(format!("{}.json", session.id));
    let json = serde_json::to_string_pretty(session)?;
    // Atomic + durable write: a crash mid-write must never corrupt an
    // existing good transcript. Write to a temp sibling, fsync it, then
    // rename over the target and fsync the directory so the rename itself
    // survives power loss (see `crate::durable`).
    let tmp = dir.join(format!(".{}.json.tmp", session.id));
    {
        let mut file =
            std::fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
        file.write_all(json.as_bytes())
            .with_context(|| format!("write {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("fsync {}", tmp.display()))?;
    }
    crate::durable::durable_rename(&tmp, &path)
        .with_context(|| format!("durable rename {} -> {}", tmp.display(), path.display()))?;

    // Split-brain invariant (one id == one file): a prior
    // `bind_workspace` rebind may have left this session's `<id>.json` in
    // another bucket. Clear every other copy so the loader can never
    // resolve a stale empty stub over this canonical file. Best-effort —
    // failed discovery or a failed rename is warned, not fatal.
    match session_copies(config_dir, session.id) {
        Ok(copies) => {
            clear_other_copies(&copies, session, &path);
        }
        Err(error) => tracing::warn!(
            session_id = %session.id,
            error = %format!("{error:#}"),
            "session: failed to discover orphaned duplicate session files"
        ),
    }

    Ok(path)
}

/// Leave `keep`, which holds `session`, as its only copy, and say how many went.
/// A copy whose rows are all in `session` is removed. Any other copy, also one
/// that cannot be read, may be the only place that has some of its rows, so it is
/// renamed to `<id>.json.kept-<ms>`, which no reader takes for a session. Copies
/// that are only another way to reach `keep` stay: a folder alias must never
/// unlink the transcript it leads to. A failure is warned, never fatal.
fn clear_other_copies(copies: &[PathBuf], session: &Session, keep: &Path) -> usize {
    if copies.len() < 2 {
        return 0;
    }
    let Ok(keep) = keep.canonicalize() else {
        return 0;
    };
    let mut cleared = 0;
    for copy in copies {
        if copy.canonicalize().is_ok_and(|resolved| resolved != keep) {
            let done = if holds_rows_of(session, copy) {
                std::fs::remove_file(copy)
            } else {
                let kept = copy.with_extension(format!("json.kept-{}", ocean_protocol::now_ms()));
                tracing::warn!(
                    session_id = %session.id,
                    kept = %kept.display(),
                    "session: another copy may have messages that this session lacks; kept it"
                );
                std::fs::rename(copy, kept)
            };
            match done {
                Ok(()) => cleared += 1,
                Err(error) => tracing::warn!(
                    path = %copy.display(),
                    error = %error,
                    "session: failed to clear orphaned duplicate session file"
                ),
            }
        }
    }
    cleared
}

/// Whether `session` starts with every row of the copy at `path`.
fn holds_rows_of(session: &Session, path: &Path) -> bool {
    let Ok(copy) = read_session(path) else {
        return false;
    };
    let row = |message: &Message| serde_json::to_value(message).ok();
    copy.messages.len() <= session.messages.len()
        && copy
            .messages
            .iter()
            .map(row)
            .eq(session.messages[..copy.messages.len()].iter().map(row))
}

/// The one file read behind both the session index and the resume load.
fn read_session_file(path: &Path) -> std::io::Result<String> {
    #[cfg(any(test, feature = "test-observe"))]
    read_observer::record(path);
    std::fs::read_to_string(path)
}

fn read_session(path: &Path) -> anyhow::Result<Session> {
    let text = read_session_file(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
}

/// Test-only counts of [`read_session_file`] calls per resolved path, so a test
/// can bound the reads a request makes without relying on time.
#[cfg(any(test, feature = "test-observe"))]
pub(crate) mod read_observer {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};

    static READS: Mutex<BTreeMap<PathBuf, usize>> = Mutex::new(BTreeMap::new());

    fn resolved(path: &Path) -> PathBuf {
        path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
    }

    pub(super) fn record(path: &Path) {
        let mut reads = READS.lock().unwrap_or_else(PoisonError::into_inner);
        *reads.entry(resolved(path)).or_default() += 1;
    }

    pub(crate) fn under(dir: &Path) -> BTreeMap<PathBuf, usize> {
        let dir = resolved(dir);
        let reads = READS.lock().unwrap_or_else(PoisonError::into_inner);
        reads
            .iter()
            .filter(|(path, _)| path.starts_with(&dir))
            .map(|(path, count)| (path.clone(), *count))
            .collect()
    }
}

#[cfg(test)]
pub fn load(config_dir: &Path, id: SessionId) -> anyhow::Result<Session> {
    match load_resumable(config_dir, id)? {
        Some(session) => Ok(session),
        None => anyhow::bail!("session {id} not found"),
    }
}

/// Load a session for resumption, distinguishing "no session file exists"
/// (Ok(None) — safe to start fresh) from failed storage discovery or a file
/// that could not be read or parsed (Err — must NOT be treated as a fresh
/// session, or the entire prior transcript is silently discarded mid-chat).
pub fn load_resumable(config_dir: &Path, id: SessionId) -> anyhow::Result<Option<Session>> {
    // Finish discovery before choosing or deleting any copy.
    let mut copies =
        session_copies(config_dir, id).with_context(|| format!("discover session {id}"))?;
    if copies.len() < 2 {
        return copies.pop().map(|path| read_session(&path)).transpose();
    }

    // Split-brain: a rebind left more than one file. Parse each distinct one,
    // keeping the first error so a session whose every copy is corrupt is
    // never treated as a fresh one.
    let mut parsed = Vec::<(PathBuf, Session)>::new();
    let mut failure = None;
    for copy in &copies {
        let path = copy
            .canonicalize()
            .with_context(|| format!("resolve {}", copy.display()))?;
        if parsed.iter().any(|(seen, _)| *seen == path) {
            continue;
        }
        match read_session(&path) {
            Ok(session) => parsed.push((path, session)),
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }

    // Deterministic winner: newest updated_ms, then most messages, then
    // lexicographically largest path — a stable, FS-order-independent
    // tiebreak so even two truly-identical copies resolve to one.
    let winner = parsed.into_iter().max_by(|(path_a, a), (path_b, b)| {
        (a.updated_ms, a.messages.len(), path_a).cmp(&(b.updated_ms, b.messages.len(), path_b))
    });
    let Some((path, session)) = winner else {
        return Err(failure.expect("copies that all failed to parse left an error"));
    };

    // Self-heal: clear every other copy so the next load is deterministic
    // even without a follow-up save.
    if clear_other_copies(&copies, &session, &path) > 0 {
        tracing::warn!(
            session_id = %id,
            winner = %path.display(),
            "session: multiple files found for one id; loaded the newest and cleared the rest"
        );
    }
    Ok(Some(session))
}

/// Every copy of `<id>.json` in the store: at most one per folder, plus a loose
/// legacy file.
///
/// A folder or copy that cannot be examined is an error, never an absence: a
/// readable copy must not win while the state of another one is unknown. Folder
/// symlinks are followed.
fn session_copies(config_dir: &Path, id: SessionId) -> anyhow::Result<Vec<PathBuf>> {
    let root = sessions_dir(config_dir);
    let name = format!("{id}.json");
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("read {}", root.display())),
    };
    let stat =
        |path: &Path| metadata_if_present(path).with_context(|| format!("stat {}", path.display()));
    let mut folders = vec![root.clone()];
    for entry in entries {
        let entry = entry.with_context(|| format!("read {}", root.display()))?;
        let path = entry.path();
        // The listing already says what most entries are.
        let is_folder = match entry.file_type() {
            Ok(kind) if !kind.is_symlink() => kind.is_dir(),
            _ => stat(&path)?.is_some_and(|metadata| metadata.is_dir()),
        };
        if is_folder {
            folders.push(path);
        }
    }
    let mut copies = Vec::new();
    for folder in folders {
        let copy = folder.join(&name);
        if stat(&copy)?.is_some() {
            copies.push(copy);
        }
    }
    Ok(copies)
}

/// `None` for a vanished entry or a dangling symlink. Every other failure stays
/// an error.
fn metadata_if_present(path: &Path) -> std::io::Result<Option<std::fs::Metadata>> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether a person asked for this, as far as the latest request goes that a
/// handover, a compaction and a hide step repeat. Advice from the runtime, the
/// notice of an earlier compaction, a wake, the daemon's continuation of a turn and that
/// of a hook are no requests, except a continuation that holds the only copy of one.
pub(crate) fn is_request(message: &Message) -> bool {
    let Message::User { content, .. } = message else {
        return false;
    };
    let text = content.first().and_then(Content::as_text);
    let text = text.unwrap_or_default();
    let asked = strip_injected_turn_prep(text);
    let shows = |part: &Content| matches!(part, Content::Image { .. });
    !message.is_runtime_note()
        && text != COMPACTED_NOTICE
        && (!asked.trim().is_empty() || content.iter().any(shows))
        && (!asked.starts_with(CONTINUATION_MARKER) || asked.contains(CONTINUATION_IN_FULL))
        && !asked.starts_with(wake::MARKER)
}

/// How many messages carry what a person or a program typed. Feeds the message
/// rule of `ocean_core::is_interactive_session`.
pub(crate) fn count_real_user_messages(messages: &[Message]) -> usize {
    messages.iter().filter_map(real_user_text).count()
}

/// What was typed in a user message, without the surface flag and the injected
/// turn-prep. `None` when that is nothing, agent-injected context, a wake or the
/// daemon's own continuation of a turn.
fn real_user_text(message: &Message) -> Option<String> {
    const NOISE: [&str; 8] = [
        "<environment_context",
        "<user_instructions",
        "<cwd>",
        "# AGENTS.md",
        "<system",
        "Caveat:",
        CONTINUATION_MARKER,
        wake::MARKER,
    ];
    let Message::User { content, .. } = message else {
        return None;
    };
    if message.is_runtime_note() {
        return None;
    }
    let text = content
        .iter()
        .filter_map(|c| c.as_text())
        .collect::<Vec<_>>()
        .join("\n");
    let text = strip_injected_turn_prep(strip_surface_flag(text.trim_start())).trim_start();
    (!text.is_empty() && !NOISE.iter().any(|n| text.starts_with(n))).then(|| text.to_owned())
}

/// Untruncated text of the first user message, if any. The display-title
/// derivation cleans and truncates this itself, so it needs the raw text — the
/// legacy Longhouse-block strip keys off the `\n\n` separator that
/// [`truncate_title`]'s whitespace-squash would otherwise erase.
fn first_user_raw(messages: &[Message]) -> Option<String> {
    messages.iter().find_map(|message| match message {
        Message::User { content, .. } if !message.is_runtime_note() => content
            .iter()
            .find_map(|content| content.as_text().map(str::to_string)),
        _ => None,
    })
}

/// Strip a leading surface flag (`[WEB] `, `[TUI] `, …) if present. The runtime
/// prefixes every persisted user message with the surface flag; it is not part
/// of the user's words, so the label derivation drops it. Only a flag that
/// [`clients::is_flag`] knows goes, never any all-caps token, so a user prompt
/// that opens with its OWN bracketed token (`[TODO] …`) is left intact.
fn strip_surface_flag(text: &str) -> &str {
    let Some(rest) = text.strip_prefix('[') else {
        return text;
    };
    let Some(close) = rest.find(']') else {
        return text;
    };
    if !clients::is_flag(&rest[..close]) {
        return text;
    }
    rest[close + 1..].trim_start()
}

/// Strip a leading Longhouse advisory block for LEGACY sessions whose stored
/// first message was composed before the [`Session::title`] field existed. The
/// daemon prepends the block as `{block}\n\n{prompt}`, so when the (flag-
/// stripped) text opens with the advisory marker, drop through the first blank
/// line to recover the user's prompt. New sessions carry an explicit `title`
/// and never reach this path. Deliberately narrow — a marker-anchored fallback
/// for the OCEAN-318 pollution this field was added to fix, not a general
/// prompt un-composer.
///
/// The daemon now renders every bullet on one line, so the block's first blank
/// line is its end. Bodies stored before that carried multi-paragraph skill
/// descriptions (blank lines INSIDE the block); for those, when a later blank
/// line is followed by the next layer the daemon stacks after Longhouse (the
/// folder-agent frame or operator guidance), the block is taken to end there.
fn strip_longhouse_block(text: &str) -> &str {
    const MARKER: &str = turn_notes::ADVICE_START;
    const NEXT_LAYERS: &[&str] = &[
        "\n\n[folder-agent instructions]\n",
        "\n\nOperator guidance for this turn:",
    ];
    if text.starts_with(MARKER) {
        if let Some(idx) = NEXT_LAYERS
            .iter()
            .filter_map(|layer| text.find(layer))
            .min()
        {
            return text[idx + 2..].trim_start();
        }
        if let Some(idx) = text.find("\n\n") {
            return text[idx + 2..].trim_start();
        }
    }
    text
}

/// Strip a leading operator-guidance block. `apply_turn_guidance` in the daemon
/// prepends the per-turn operator hints as `{block}\n\n{prompt}` with the header
/// `Operator guidance for this turn:`; same marker-anchored, `\n\n`-terminated
/// shape as [`strip_longhouse_block`] (the block's own lines use single `\n`, so
/// the first blank line bounds it). Kept in sync with the daemon renderer by
/// `render_turn_guidance_block_anchors_display_strip_marker` in ocean-daemon.
fn strip_operator_guidance_block(text: &str) -> &str {
    const MARKER: &str = "Operator guidance for this turn:";
    if text.starts_with(MARKER) {
        if let Some(idx) = text.find("\n\n") {
            return text[idx + 2..].trim_start();
        }
    }
    text
}

/// Strip a leading folder-as-agent instruction block (TASK-54). Both daemon
/// injection sites (`agent_turn` in `main.rs` and the persistent-room convene
/// path) wrap the resolved `instructions.md` in an explicit
/// `[folder-agent instructions]` … `[end folder-agent instructions]` frame via
/// `compose_folder_agent_prompt`, so the layer is strippable even though the
/// instructions body may itself contain blank lines (which would defeat the
/// `\n\n`-terminated peel the other layers use). Anchored on the exact header
/// line and bounded by the exact footer line, so genuine user text is untouched
/// unless it reproduces BOTH sentinels. Kept in sync with the daemon renderer by
/// `folder_agent_block_anchors_display_strip_marker` in ocean-daemon.
fn strip_folder_agent_block(text: &str) -> &str {
    const HEADER: &str = "[folder-agent instructions]\n";
    const FOOTER: &str = "\n[end folder-agent instructions]\n\n";
    if let Some(rest) = text.strip_prefix(HEADER) {
        if let Some(idx) = rest.find(FOOTER) {
            return rest[idx + FOOTER.len()..].trim_start();
        }
    }
    text
}

/// Strip a leading `## Browser context` block (TASK-54). `apply_browser_context`
/// in the daemon renders the surface-supplied tab state as a header line, a fixed
/// description line, and one-line bullets, then `\n\n{prompt}` — with NO internal
/// blank line, so the first `\n\n` cleanly bounds the block (the earlier layout
/// carried a blank line after the header and could not be peeled). Anchored on the
/// two-line header+description prefix rather than the bare `## Browser context`
/// heading so a user message that merely opens with that heading is not stripped.
/// Kept in sync with the daemon renderer by
/// `browser_context_block_anchors_display_strip_marker` in ocean-daemon.
fn strip_browser_context_block(text: &str) -> &str {
    const MARKER: &str =
        "## Browser context\nThe operator's browser surface reported this live state:\n";
    if text.starts_with(MARKER) {
        if let Some(idx) = text.find("\n\n") {
            return text[idx + 2..].trim_start();
        }
    }
    text
}

/// Strip a leading surface-switch notice (Fix 3, TASK-65). On a DETECTED surface
/// switch the runtime prepends a one-line notice AHEAD of the per-turn surface
/// flag, so the composed body reads
/// `[surface switch: the user is now messaging you via [{flag}] (was [{from}]).
/// Adjust your rendering and tone to this surface.]\n[{flag}] {prompt}`. Because
/// it now LEADS the body (ahead of the flag), the flag-anchored peel below would
/// match nothing and the whole preamble rendered raw in the web transcript
/// (operator-reported). Anchored on the rigid, invariant lead-in up to the
/// variable `{flag}` — `[surface switch: the user is now messaging you via [` —
/// then bounded by the notice's closing `]` + `\n` separator. The notice is a
/// single line whose ONLY `]\n` is its terminator (its internal `[FLAG]`/`[FROM]`
/// brackets are each followed by a space or `(`, never a newline), so the first
/// `]\n` cleanly bounds it regardless of the `{flag}`/`{from}` pair. Kept in sync
/// with the generator (`compose_surface_switch_notice` in ocean-agent's `lib.rs`)
/// by `surface_switch_notice_anchors_display_strip_marker`.
///
/// False-positive tradeoff: a genuine user message is stripped only if it BOTH
/// begins with that full ~50-character sentence AND contains a later `]\n`.
/// Anchoring on the whole rigid clause (not a bare `[surface switch`) makes such
/// a collision implausible for natural user text, while a reworded notice is
/// caught by the cross-crate guard test rather than silently leaking again.
fn strip_surface_switch_notice(text: &str) -> &str {
    const ANCHOR: &str = "[surface switch: the user is now messaging you via [";
    const TERMINATOR: &str = "]\n";
    if text.starts_with(ANCHOR) {
        if let Some(idx) = text.find(TERMINATOR) {
            return text[idx + TERMINATOR.len()..].trim_start();
        }
    }
    text
}

/// Peel the daemon-injected turn-prep layers off the front of a stored
/// user-message body, for DISPLAY only (TASK-50). The runtime persists the fully
/// composed prompt the model saw — the surface flag plus whatever steering blocks
/// the daemon prepended plus the user's words — but a product transcript must
/// render the user's own words, not the injected preamble. Reuses the same
/// marker-anchored primitives the session-label derivation uses
/// ([`strip_surface_flag`], [`turn_notes::strip`], [`strip_longhouse_block`],
/// [`strip_browser_context_block`], [`strip_folder_agent_block`],
/// [`strip_operator_guidance_block`]) so each marker has a single source of
/// truth. The daemon STACKS layers (`[FLAG] {notes}{longhouse}\n\n{browser}\n\n
/// {folder-agent}\n\n{guidance}\n\n{prompt}`), so this peels in a loop: each pass
/// removes at most one leading layer and repeats until the front no longer
/// matches a known marker. The loop is order-tolerant — every optional layer may
/// be absent — because it re-tries all anchors each pass against whatever now
/// leads. A body that never opened with a known marker is returned byte-for-byte
/// (no false strips): the anchoring is exact-prefix, so genuine user text that
/// merely mentions a marker mid-line is untouched.
///
/// TASK-54 closed the two former deferrals: the folder-as-agent instruction layer
/// is now framed with `[folder-agent instructions]` … `[end folder-agent
/// instructions]` sentinels at generation, and the `## Browser context` block no
/// longer carries an internal blank line, so both peel deterministically here.
///
/// TASK-65 added [`strip_surface_switch_notice`] as the FIRST peel: the Fix-3
/// surface-switch notice is emitted AHEAD of the flag, so it must come off before
/// the flag-anchored peel or the whole preamble leaks into the transcript.
fn strip_injected_turn_prep(text: &str) -> &str {
    let mut cur = text;
    loop {
        // Each sub-strip returns either `cur` unchanged or a strictly shorter
        // suffix, so an unchanged length is a sound fixpoint signal. Composed in
        // the daemon's front-to-back stack order for a single-pass peel (the
        // surface-switch notice leads, ahead of the flag); the outer loop keeps it
        // order-tolerant when layers are absent or reordered.
        let peeled = strip_operator_guidance_block(strip_folder_agent_block(
            strip_browser_context_block(strip_longhouse_block(turn_notes::strip(
                strip_surface_flag(strip_surface_switch_notice(cur)),
            ))),
        ));
        if peeled.len() == cur.len() {
            return peeled;
        }
        cur = peeled;
    }
}

/// Find the byte offset immediately after a matching closing HTML comment tag
/// (`<!--/tag-->`, tolerating inner whitespace and ASCII case).
fn find_closing_html_tag(text: &str, tag: &str) -> Option<usize> {
    let mut offset = 0;
    while let Some(rel) = text[offset..].find("<!--") {
        let start = offset + rel;
        let body = &text[start + 4..];
        let close = body.find("-->")?;
        let inner = body[..close].trim();
        if inner
            .strip_prefix('/')
            .is_some_and(|name| name.trim().eq_ignore_ascii_case(tag))
        {
            return Some(start + 4 + close + 3);
        }
        offset = start + 4 + close + 3;
    }
    None
}

/// Strip a single leading HTML comment (`<!-- ... -->`) or paired comment block
/// (such as `<!--earlier-->...<!--/earlier-->`). Unclosed comments and unclosed
/// `<!--earlier-->` blocks (for example, legacy titles truncated mid-preamble)
/// consume the remainder of `text`.
fn strip_leading_html_comment(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("<!--")?;
    let Some(close) = rest.find("-->") else {
        return Some("");
    };
    let tag = rest[..close].trim();
    let after_open = &rest[close + 3..];
    let is_simple_tag = !tag.is_empty()
        && !tag.starts_with('/')
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if is_simple_tag {
        if let Some(end) = find_closing_html_tag(after_open, tag) {
            return Some(after_open[end..].trim_start());
        }
        if tag.eq_ignore_ascii_case("earlier") {
            return Some("");
        }
    }
    Some(after_open.trim_start())
}

fn starts_with_continuation_notice(text: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "this chat moved to a fresh session",
        "this chat never ends; it moved to a fresh session",
    ];
    PREFIXES.iter().any(|prefix| {
        text.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    })
}

/// Strip a leading rollover notice (`"This chat moved to a fresh session..."`
/// or `"This chat never ends; it moved to a fresh session..."`). Drops through
/// the first blank line when present, else through the first newline, else the
/// entire line (e.g. a legacy title truncated inside the notice).
fn strip_leading_continuation_notice(text: &str) -> Option<&str> {
    if !starts_with_continuation_notice(text) {
        return None;
    }
    let blank_end = text
        .find("\n\n")
        .map(|i| i + 2)
        .into_iter()
        .chain(text.find("\r\n\r\n").map(|i| i + 4))
        .min();
    if let Some(end) = blank_end {
        return Some(text[end..].trim_start());
    }
    if let Some(nl) = text.find('\n') {
        return Some(text[nl + 1..].trim_start());
    }
    Some("")
}

/// Strip leading continuation preambles before deriving or displaying a session
/// title: HTML comment blocks (such as `<!--earlier-->...<!--/earlier-->` or
/// standalone `<!-- ... -->` comments) and `"This chat moved to a fresh
/// session"` rollover notices. Returns `text` unchanged when no preamble leads
/// the input.
pub fn strip_continuation_preamble(text: &str) -> &str {
    let mut cur = text;
    loop {
        let trimmed = cur.trim_start();
        let next = strip_leading_html_comment(trimmed)
            .or_else(|| strip_leading_continuation_notice(trimmed));
        match next {
            Some(rest) if rest.len() < cur.len() => cur = rest,
            _ => return cur,
        }
    }
}

/// The switcher/label title for a session: the explicit [`Session::title`]
/// captured from the original prompt when present (with any legacy continuation
/// preamble stripped), otherwise the first user message with injected turn-prep
/// layers and continuation preambles stripped, then truncated. A first message
/// that is not saved yet is taken from its turn.
pub(crate) fn session_display_title(session: &Session) -> String {
    if let Some(title) = session.title.as_deref() {
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            let cleaned = strip_continuation_preamble(trimmed).trim();
            if !cleaned.is_empty() {
                return if cleaned.len() == trimmed.len() {
                    trimmed.to_string()
                } else {
                    truncate_title(cleaned)
                };
            }
        }
    }
    let unsaved = || Some(session.durable_turn.as_ref()?.prompt.clone());
    match first_user_raw(&session.messages).or_else(unsaved) {
        Some(raw) => {
            let mut cur = raw.as_str();
            loop {
                let next = strip_continuation_preamble(strip_injected_turn_prep(cur));
                if next.len() == cur.len() {
                    break;
                }
                cur = next;
            }
            truncate_title(cur)
        }
        None => String::new(),
    }
}

pub(crate) fn session_detail(session: Session) -> SessionDetail {
    let shown = with_targets(&session.messages);
    let transcript = shown.iter().map(transcript_entry).collect();
    let tool_context = (0..)
        .zip(shown.iter())
        .flat_map(|(row, message)| {
            let native = native_steps::steps(row, message).into_iter();
            let native = native.flat_map(|(call, result)| [call, result]);
            native.chain(tool_context_entries(message))
        })
        .collect();
    let messages = session
        .messages
        .iter()
        .map(|message| serde_json::to_value(message).unwrap_or(Value::Null))
        .collect();
    SessionDetail {
        transcript,
        tool_context,
        messages,
        ..session_head(session)
    }
}

/// Everything a session detail says besides the transcript itself.
fn session_head(session: Session) -> SessionDetail {
    SessionDetail {
        title: session_display_title(&session),
        id: session.id,
        created_ms: session.created_ms,
        updated_ms: session.updated_ms,
        model: session.model,
        provider: session.provider,
        requested_model: session.requested_model,
        reroute_reason: session.reroute_reason,
        effective_model: session.effective_model,
        effective_provider: session.effective_provider,
        last_turn_status: session.last_turn_status,
        last_turn_error: session.last_turn_error,
        model_rounds: session.model_rounds,
        last_turn_model_rounds: session.last_turn_model_rounds,
        context: session.context,
        durable_turn: session.durable_turn,
        config_revision: session.config_revision,
        turns: session.messages.len() as u32,
        state: SessionRunState::Stored,
        resumable: true,
        active_requests: Vec::new(),
        pending_permissions: Vec::new(),
        // No steer outcomes or terminal turn records at this layer; the
        // daemon's `enrich_session_detail` owns both (it records them while
        // turns run). Older daemons leave them empty on the wire (#148).
        steering: Vec::new(),
        finished_requests: Vec::new(),
        transcript_start: None,
        has_older: false,
        transcript: Vec::new(),
        tool_context: Vec::new(),
        components: Vec::new(),
        messages: Vec::new(),
        workspace_root: session.workspace_root,
        cwd: session.cwd,
        git_branch: session.git_branch,
        git_commit: session.git_commit,
        client_type: session.client_type,
        client_profile: session.client_profile,
        // Resolved by the daemon's `enrich_session_detail` from
        // `workspace_root` (it owns the project store path); the agent layer
        // has no project index, so it leaves the binding unresolved here.
        owning_project: None,
    }
}

fn sync_message_is_projectable(message: &Message) -> bool {
    let content = match message {
        Message::User { content, .. } if !message.is_runtime_note() => content,
        Message::Assistant(assistant) => &assistant.content,
        Message::User { .. } | Message::ToolResult(_) => return false,
    };
    content.iter().any(|block| match block {
        Content::Text { text } => !text.is_empty(),
        Content::Image { .. } => true,
        _ => false,
    })
}

pub(crate) fn session_sync_snapshot(session: &Session) -> ocean_core::SessionSyncSnapshot {
    let visible_count = session
        .messages
        .iter()
        .filter(|message| sync_message_is_projectable(message))
        .count();
    let mut transcript = Vec::new();
    let mut used_text_bytes = 0usize;
    let mut truncated_text_bytes = 0u64;

    for message in session
        .messages
        .iter()
        .rev()
        .filter(|message| sync_message_is_projectable(message))
        .take(ocean_core::SESSION_SYNC_MAX_VISIBLE_MESSAGES)
    {
        let remaining =
            ocean_core::SESSION_SYNC_MAX_VISIBLE_TEXT_BYTES.saturating_sub(used_text_bytes);
        if remaining == 0 {
            break;
        }
        let (role, content, timestamp_ms, is_error) = match message {
            Message::User { content, timestamp } => ("user", content, Some(*timestamp), None),
            Message::Assistant(assistant) => (
                "assistant",
                &assistant.content,
                Some(assistant.timestamp),
                assistant.error_message.as_ref().map(|_| true),
            ),
            Message::ToolResult(_) => unreachable!("tool rows filtered above"),
        };
        // The compaction/refresh sync transcript is a visible transcript clients
        // replace from, so it gets the same TASK-50 display strip as the detail
        // projection, before a long row is cut at its front.
        let whole = text_from_content(content);
        let shown = match role {
            "user" => strip_injected_turn_prep(&whole),
            _ => &whole,
        };
        let (mut text, omitted) = visible_text_tail(shown, remaining);
        if text.is_empty()
            && content
                .iter()
                .any(|block| matches!(block, Content::Image { .. }))
        {
            const IMAGE_MARKER: &str = "[image attachment]";
            text.push_str(&IMAGE_MARKER[..IMAGE_MARKER.len().min(remaining)]);
        }
        if text.is_empty() {
            continue;
        }
        used_text_bytes = used_text_bytes.saturating_add(text.len());
        truncated_text_bytes = truncated_text_bytes.saturating_add(omitted as u64);
        transcript.push(SessionTranscriptEntry {
            role: role.into(),
            timestamp_ms,
            text,
            images: Vec::new(),
            tool_call_id: None,
            tool_name: None,
            is_error,
            call: None,
        });
        if omitted > 0 {
            break;
        }
    }
    transcript.reverse();

    ocean_core::SessionSyncSnapshot {
        session_id: session.id,
        model: session.model.clone(),
        provider: session.provider.clone(),
        config_revision: session.config_revision,
        truncated_messages: visible_count.saturating_sub(transcript.len()) as u64,
        truncated_text_bytes,
        transcript,
    }
}

fn visible_text_tail(text: &str, max_bytes: usize) -> (String, usize) {
    let mut omitted = text.len().saturating_sub(max_bytes);
    while !text.is_char_boundary(omitted) {
        omitted += 1;
    }
    (text[omitted..].to_owned(), omitted)
}

pub(super) fn transcript_entry(message: &Message) -> SessionTranscriptEntry {
    match message {
        Message::User { content, timestamp } => {
            // Persisted user bodies carry the fully composed prompt (surface flag
            // + injected steering blocks + the user's words); render only the
            // user's words (TASK-50). Applied to every user turn, not just the
            // first — the advisory is injected per turn. A runtime note holds
            // none of them; its entry stays, without text, because an entry's
            // index is its message's index.
            let composed = if message.is_runtime_note() {
                String::new()
            } else {
                text_from_content(content)
            };
            SessionTranscriptEntry {
                role: "user".into(),
                timestamp_ms: Some(*timestamp),
                text: strip_injected_turn_prep(&composed).to_string(),
                images: images_from_content(content),
                tool_call_id: None,
                tool_name: None,
                is_error: None,
                call: None,
            }
        }
        Message::Assistant(assistant) => SessionTranscriptEntry {
            role: "assistant".into(),
            timestamp_ms: Some(assistant.timestamp),
            text: text_from_content(&assistant.content),
            images: images_from_content(&assistant.content),
            tool_call_id: None,
            tool_name: None,
            is_error: assistant.error_message.as_ref().map(|_| true),
            call: None,
        },
        Message::ToolResult(tool) => SessionTranscriptEntry {
            role: "tool".into(),
            timestamp_ms: Some(tool.timestamp),
            text: said_by_tool(&tool.content),
            images: images_from_content(&tool.content),
            tool_call_id: Some(tool.tool_call_id.clone()),
            tool_name: Some(tool.tool_name.clone()),
            is_error: Some(tool.is_error),
            call: None,
        },
    }
}

fn tool_context_entries(message: &Message) -> Vec<SessionToolContext> {
    match message {
        Message::Assistant(assistant) => assistant
            .content
            .iter()
            .filter_map(|content| match content {
                Content::ToolCall {
                    id,
                    name,
                    arguments,
                    ..
                } => Some(SessionToolContext {
                    kind: "call".into(),
                    tool_call_id: id.clone(),
                    tool_name: name.clone(),
                    arguments: Some(arguments.clone()),
                    is_error: None,
                    text: String::new(),
                }),
                _ => None,
            })
            .collect(),
        Message::ToolResult(tool) => vec![SessionToolContext {
            kind: "result".into(),
            tool_call_id: tool.tool_call_id.clone(),
            tool_name: tool.tool_name.clone(),
            arguments: None,
            is_error: Some(tool.is_error),
            text: said_by_tool(&tool.content),
        }],
        Message::User { .. } => Vec::new(),
    }
}

/// The text of a result without what hooks added to it for the model.
fn said_by_tool(content: &[Content]) -> String {
    let texts = content.iter().filter_map(Content::as_text);
    texts
        .filter(|text| !turn_notes::is_hook_context(text))
        .collect()
}

/// Public/display transcript text. Provider reasoning remains in raw persisted
/// messages for same-provider replay, but is never projected to clients or
/// indexed by history search.
fn text_from_content(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|content| match content {
            Content::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

/// Project `Content::Image` blocks to lightweight `ImageMeta` (mime_type
/// only — never the base64 `data`). `text_from_content` drops Image blocks,
/// so without this an image-bearing turn would render as empty text and a
/// replaying client would lose all evidence an image was attached
/// (OCEAN-177). The raw bytes remain in `SessionDetail::messages`.
fn images_from_content(content: &[Content]) -> Vec<ImageMeta> {
    content
        .iter()
        .filter_map(|content| match content {
            Content::Image { mime_type, .. } => Some(ImageMeta {
                mime_type: mime_type.clone(),
            }),
            _ => None,
        })
        .collect()
}

pub(crate) fn truncate_title(text: &str) -> String {
    let squashed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if squashed.chars().count() <= 70 {
        squashed
    } else {
        format!("{}…", squashed.chars().take(70).collect::<String>())
    }
}

#[cfg(test)]
mod config_revision_tests {
    use super::*;

    #[test]
    fn legacy_session_revision_defaults_to_zero_and_model_pins_advance_it() {
        let mut session: Session = serde_json::from_value(serde_json::json!({
            "id": SessionId::new_v4(),
            "created_ms": 1,
            "updated_ms": 1,
            "model": "legacy-model",
            "provider": "legacy-provider",
            "messages": []
        }))
        .expect("legacy session remains readable");

        assert_eq!(session.config_revision, 0);
        session.set_model("model-a".into(), "provider-a".into());
        session.set_model("model-b".into(), "provider-b".into());
        assert_eq!(session.config_revision, 2);
        assert_eq!(session.model, "model-b");
        assert_eq!(session.provider, "provider-b");
    }
}

#[cfg(test)]
mod workspace_slug_tests {
    use super::*;

    #[test]
    fn workspace_slug_replaces_path_separators_and_spaces() {
        assert_eq!(
            workspace_slug(Path::new("/Users/a/my proj")),
            "-Users-a-my-proj"
        );
        assert_eq!(workspace_slug(Path::new(r"C:\Users\a")), "-C--Users-a");
        assert_eq!(workspace_slug(Path::new("")), "-");
    }
}

#[cfg(test)]
mod history_search_tests {
    use super::*;

    fn stored_session(messages: Vec<Message>) -> Session {
        Session {
            id: SessionId::new_v4(),
            created_ms: 10,
            updated_ms: 100,
            model: "fake".into(),
            provider: "fake".into(),
            config_revision: 0,
            messages,
            context_history: None,
            workspace_root: Some("/tmp/history-workspace".into()),
            cwd: Some("/tmp/history-workspace".into()),
            git_branch: None,
            git_commit: None,
            client_type: None,
            client_profile: None,
            title: None,
            title_source: None,
            title_calls: 0,
            requested_model: None,
            reroute_reason: None,
            effective_model: None,
            effective_provider: None,
            finished_route: None,
            last_turn_status: None,
            last_turn_error: None,
            model_rounds: 0,
            last_turn_model_rounds: None,
            context: None,
            durable_turn: None,
            pending_continuation: None,
            goal: None,
            goal_in_context: false,
            room_session: false,
            rows_dropped: false,
            edits: EditRecord::default(),
            undone: Vec::new(),
            local_only: None,
            native_conversation: None,
            notices: Vec::new(),
        }
    }

    fn assistant_text(text: &str, timestamp: i64) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![Content::text(text)],
            api: "messages".into(),
            provider: "fake".into(),
            model: "fake".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            native_run: None,
            timestamp,
        })
    }

    // A legacy session file (predating effective_model/effective_provider) must
    // still deserialize — both new fields fall back to None via serde default.
    #[test]
    fn legacy_session_file_without_effective_fields_deserializes() {
        let json = r#"{
            "id": "2f1c0f7a-0000-4000-8000-000000000001",
            "created_ms": 100,
            "updated_ms": 200,
            "model": "claude-opus-5-5",
            "provider": "claude-code",
            "config_revision": 1,
            "messages": []
        }"#;
        let session: Session = serde_json::from_str(json).expect("legacy session parses");
        assert_eq!(session.model, "claude-opus-5-5");
        assert_eq!(session.provider, "claude-code");
        assert_eq!(session.effective_model, None);
        assert_eq!(session.effective_provider, None);
        assert_eq!(session.requested_model, None);
        assert_eq!(session.reroute_reason, None);
    }

    #[test]
    fn history_search_ranks_display_text_and_excludes_tool_payloads() {
        let tmp = tempfile::tempdir().unwrap();
        let mut lexical = Message::user_text("Ocean is calm today; the blue horizon is clear.");
        if let Message::User { timestamp, .. } = &mut lexical {
            *timestamp = 150;
        }
        let mut assistant = assistant_text("The blue ocean deployment is ready.", 200);
        if let Message::Assistant(message) = &mut assistant {
            message.content.push(Content::Thinking {
                thinking: "private reasoning sentinel must never be searched".into(),
                thinking_signature: None,
            });
        }
        let session = stored_session(vec![
            lexical,
            assistant,
            Message::ToolResult(ocean_protocol::ToolResultMessage {
                tool_call_id: "secret-call".into(),
                tool_name: "provider_payload".into(),
                content: vec![Content::text("blue ocean must never be searched")],
                is_error: false,
                timestamp: 300,
            }),
        ]);
        save(tmp.path(), &session).unwrap();

        let hits = SessionIndex::new(tmp.path())
            .search("blue ocean", 20)
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].match_kind, HistoryMatchKind::Exact);
        assert_eq!(hits[0].role, "assistant");
        assert_eq!(hits[1].match_kind, HistoryMatchKind::Lexical);
        assert!(hits
            .iter()
            .all(|hit| !hit.excerpt.contains("never be searched")));
        assert!(hits
            .iter()
            .all(|hit| hit.hit_id.starts_with(&session.id.to_string())));
        assert!(
            SessionIndex::new(tmp.path())
                .search("private reasoning sentinel", 20)
                .unwrap()
                .is_empty(),
            "provider thinking must not enter history search"
        );
    }

    /// A runtime note stays a row of the session, so every row after it keeps
    /// its index, but it is nobody's message.
    #[test]
    fn a_runtime_note_keeps_its_row_and_is_never_shown() {
        let tmp = tempfile::tempdir().unwrap();
        let session = stored_session(vec![
            Message::runtime_note("3 more rounds."),
            Message::user_text("[TUI] Sail to the harbor."),
            assistant_text("Casting off.", 2),
            Message::runtime_note("1 more round."),
            assistant_text("We reached the harbor.", 3),
        ]);
        save(tmp.path(), &session).unwrap();

        assert_eq!(session_display_title(&session), "Sail to the harbor.");
        assert_eq!(count_real_user_messages(&session.messages), 1);
        let index = SessionIndex::new(tmp.path());
        assert_eq!(index.search("more round", 20).unwrap(), []);
        let mut found: Vec<_> = index
            .search("harbor", 20)
            .unwrap()
            .into_iter()
            .map(|hit| hit.hit_id)
            .collect();
        found.sort();
        assert_eq!(
            found,
            [format!("{}:1", session.id), format!("{}:4", session.id)]
        );

        let sync = session_sync_snapshot(&session);
        let synced: Vec<_> = sync.transcript.iter().map(|row| &*row.text).collect();
        assert_eq!(
            synced,
            [
                "Sail to the harbor.",
                "Casting off.",
                "We reached the harbor."
            ]
        );
        assert_eq!(sync.truncated_messages, 0);

        let detail = session_detail(session);
        let rows: Vec<_> = detail
            .transcript
            .iter()
            .map(|row| (&*row.role, &*row.text))
            .collect();
        assert_eq!(
            rows,
            [
                ("user", ""),
                ("user", "Sail to the harbor."),
                ("assistant", "Casting off."),
                ("user", ""),
                ("assistant", "We reached the harbor."),
            ]
        );
        assert_eq!(detail.messages.len(), rows.len());
    }

    #[test]
    fn history_hit_serializes_null_workspace_for_legacy_sessions() {
        let hit = HistorySearchHit {
            hit_id: "session:0".into(),
            session_id: SessionId::new_v4(),
            session_title: "Legacy".into(),
            role: "user".into(),
            excerpt: "remember this".into(),
            timestamp_ms: None,
            workspace_root: None,
            score: 3.0,
            match_kind: HistoryMatchKind::Exact,
        };
        let value = serde_json::to_value(hit).unwrap();
        assert!(value.get("workspace_root").is_some());
        assert!(value["workspace_root"].is_null());
    }

    #[test]
    fn history_search_fuzzy_is_deterministic_limited_and_unicode_bounded() {
        let tmp = tempfile::tempdir().unwrap();
        let long_text = format!(
            "{} blazing nightly cargo hold {}",
            "🌊".repeat(300),
            "🌊".repeat(300)
        );
        let session = stored_session(vec![Message::user_text(long_text)]);
        save(tmp.path(), &session).unwrap();
        let legacy = sessions_dir(tmp.path()).join("legacy");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("malformed.json"), "not json").unwrap();

        let first = SessionIndex::new(tmp.path()).search("blnch", 1).unwrap();
        let second = SessionIndex::new(tmp.path()).search("blnch", 1).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].match_kind, HistoryMatchKind::Fuzzy);
        assert!(first[0].excerpt.chars().count() <= 240);
        assert!(first[0].excerpt.contains("blazing nightly cargo h"));
        assert!(first[0].excerpt.starts_with('…'));
        assert!(first[0].excerpt.ends_with('…'));
    }

    #[test]
    fn save_roundtrips_durably_and_leaves_no_temp() {
        let tmp = tempfile::tempdir().unwrap();
        let session = stored_session(vec![
            Message::user_text("durable transcript survives power loss"),
            assistant_text("acknowledged", 200),
        ]);

        // Save exercises the durable temp+fsync+rename+dir-fsync path.
        let path = save(tmp.path(), &session).unwrap();
        assert!(path.exists(), "saved transcript file must exist");

        // The temp sibling must have been renamed away, not left behind.
        let dir = path.parent().unwrap();
        let leftover_temp: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(&format!(".{}", session.id))
            })
            .collect();
        assert!(
            leftover_temp.is_empty(),
            "durable_rename must consume the temp file, found {leftover_temp:?}"
        );

        // Contents round-trip intact.
        let loaded = load(tmp.path(), session.id).unwrap();
        assert_eq!(loaded.id, session.id);
        assert_eq!(loaded.messages.len(), session.messages.len());
    }
}

#[cfg(test)]
mod title_tests {
    use super::*;

    /// The header of the advisory block as saved chats of earlier versions have
    /// it. The strip fallback anchors on how it starts, like today's
    /// (`ocean_skills::hints`).
    const LONGHOUSE_MARKER: &str =
        "Longhouse consult (advisory — relevant skills/SOPs for this turn; \
         recommendations only, not granted capabilities; you still route every \
         action through the normal permission gates):";

    fn session_with(title: Option<&str>, first_user: &str) -> Session {
        let mut s = Session::new_with_id(
            SessionId::new_v4(),
            &ocean_protocol::Model::anthropic_claude_sonnet_4_6(),
        );
        s.title = title.map(str::to_string);
        s.messages = vec![
            Message::user_text(first_user),
            Message::Assistant(AssistantMessage {
                content: vec![Content::text("ok")],
                api: "messages".into(),
                provider: "fake".into(),
                model: "fake".into(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                native_run: None,
                timestamp: 1,
            }),
        ];
        s
    }

    /// Prompt-path shape: the persisted first message is the composed prompt
    /// (surface flag + Longhouse advisory + the user's words), but the explicit
    /// `title` was captured from the ORIGINAL prompt, so the label is the user's
    /// words — not the injected boilerplate every session would otherwise share.
    #[test]
    fn explicit_title_wins_over_longhouse_composed_first_message() {
        let composed = format!("[WEB] {LONGHOUSE_MARKER}\n- skill\n\nfix the parser bug");
        let s = session_with(Some("fix the parser bug"), &composed);
        assert_eq!(session_display_title(&s), "fix the parser bug");
    }

    /// agent_turn-path shape: the composed prompt stacks room/operator guidance
    /// AND the Longhouse advisory above the user's words. The explicit title
    /// (original prompt) still wins, proving the fix is layer-agnostic — guidance
    /// layering has the same prepend shape and would pollute the title too.
    #[test]
    fn explicit_title_wins_over_guidance_and_longhouse_layers() {
        let composed = format!(
            "[TUI] Room guidance: keep replies terse.\n\n{LONGHOUSE_MARKER}\n- skill\n\nship the release",
        );
        let s = session_with(Some("ship the release"), &composed);
        assert_eq!(session_display_title(&s), "ship the release");
    }

    /// Legacy fallback (write-time case): sessions created before the `title`
    /// field carry `None`, so the label derives from the composed first message.
    /// The surface flag and the leading Longhouse advisory block are stripped to
    /// recover the user's words, retroactively cleaning polluted legacy titles.
    #[test]
    fn legacy_session_strips_surface_flag_and_longhouse_block() {
        let composed =
            format!("[WEB] {LONGHOUSE_MARKER}\n- skill-a\n- skill-b\n\nfix the parser bug");
        let s = session_with(None, &composed);
        assert_eq!(session_display_title(&s), "fix the parser bug");
    }

    /// A legacy first message with only the surface flag (no Longhouse block —
    /// consult opted out or empty) still drops the flag to the user's words.
    #[test]
    fn legacy_session_strips_surface_flag_without_longhouse() {
        let s = session_with(None, "[TUI] just a normal prompt");
        assert_eq!(session_display_title(&s), "just a normal prompt");
    }

    /// A user prompt that merely opens with a bracketed non-flag token (mixed
    /// case, not a surface flag) is left intact — the strip only removes an
    /// all-uppercase flag tag.
    #[test]
    fn non_flag_bracket_prefix_is_preserved() {
        let s = session_with(None, "[TODO] wire up the button");
        assert_eq!(session_display_title(&s), "[TODO] wire up the button");
    }

    /// `ensure_title` captures the first turn's prompt and never relabels on
    /// later turns; blank input is ignored so an empty turn can't erase it.
    #[test]
    fn ensure_title_first_write_wins_and_ignores_blank() {
        let mut s = Session::new_with_id(
            SessionId::new_v4(),
            &ocean_protocol::Model::anthropic_claude_sonnet_4_6(),
        );
        assert_eq!(s.title, None);
        s.ensure_title("   ");
        assert_eq!(s.title, None, "blank input must not set a title");
        s.ensure_title("original prompt");
        assert_eq!(s.title.as_deref(), Some("original prompt"));
        s.ensure_title("a later turn's prompt");
        assert_eq!(
            s.title.as_deref(),
            Some("original prompt"),
            "first write wins; resumes never relabel"
        );
    }

    /// `ensure_title` stores the truncated/whitespace-squashed form so the
    /// persisted label matches what the read side renders.
    #[test]
    fn ensure_title_truncates_like_the_read_side() {
        let long = "word ".repeat(40);
        let mut s = Session::new_with_id(
            SessionId::new_v4(),
            &ocean_protocol::Model::anthropic_claude_sonnet_4_6(),
        );
        s.ensure_title(&long);
        let expected = truncate_title(&long);
        assert_eq!(s.title.as_deref(), Some(expected.as_str()));
        assert_eq!(s.title_source, Some(TitleSource::Auto));
        assert!(expected.ends_with('…'));
    }

    #[test]
    fn strip_continuation_preamble_removes_html_comments_and_rollover_notice() {
        let earlier_block = "<!--earlier-->\n\
            This chat never ends; it moved to a fresh session. The last things said, oldest first:\n\n\
            John: old topic\n\n\
            You: old reply\n\
            <!--/earlier-->\n\n\
            fix the flaky parser test";
        assert_eq!(
            strip_continuation_preamble(earlier_block),
            "fix the flaky parser test"
        );

        let plain_notice =
            "This chat moved to a fresh session. Summary of prior work.\n\nship the patch";
        assert_eq!(strip_continuation_preamble(plain_notice), "ship the patch");

        let single_line_notice = "This chat moved to a fresh session.\nwire up the endpoint";
        assert_eq!(
            strip_continuation_preamble(single_line_notice),
            "wire up the endpoint"
        );

        let standalone_comment = "<!-- continuation: parent-123 -->\nThis chat moved to a fresh session.\n\nactual prompt";
        assert_eq!(
            strip_continuation_preamble(standalone_comment),
            "actual prompt"
        );

        let truncated_earlier = "<!--earlier--> This chat moved to a fresh session. The last…";
        assert_eq!(strip_continuation_preamble(truncated_earlier), "");

        let normal = "fix bug <!-- keep inline comment -->";
        assert_eq!(strip_continuation_preamble(normal), normal);
    }

    #[test]
    fn ensure_title_strips_preamble_and_marks_auto_source() {
        let mut s = Session::new_with_id(
            SessionId::new_v4(),
            &ocean_protocol::Model::anthropic_claude_sonnet_4_6(),
        );
        assert_eq!(s.title_source, None);

        // Preamble-only input leaves title and title_source unset.
        s.ensure_title("<!--earlier-->\nThis chat moved to a fresh session.\n<!--/earlier-->\n");
        assert_eq!(s.title, None);
        assert_eq!(s.title_source, None);

        s.ensure_title(
            "<!--earlier-->\nThis chat moved to a fresh session.\n<!--/earlier-->\n\n\
             investigate memory leak",
        );
        assert_eq!(s.title.as_deref(), Some("investigate memory leak"));
        assert_eq!(s.title_source, Some(TitleSource::Auto));

        // First-write-wins for auto titles.
        s.ensure_title("second turn prompt");
        assert_eq!(s.title.as_deref(), Some("investigate memory leak"));
        assert_eq!(s.title_source, Some(TitleSource::Auto));
    }

    #[test]
    fn ensure_title_never_overwrites_user_title() {
        let mut s = Session::new_with_id(
            SessionId::new_v4(),
            &ocean_protocol::Model::anthropic_claude_sonnet_4_6(),
        );
        s.set_user_title("Pinned release checklist");
        assert_eq!(s.title.as_deref(), Some("Pinned release checklist"));
        assert_eq!(s.title_source, Some(TitleSource::User));

        s.ensure_title("some new prompt");
        assert_eq!(s.title.as_deref(), Some("Pinned release checklist"));
        assert_eq!(s.title_source, Some(TitleSource::User));

        // Even if title were absent while title_source is User, ensure_title
        // respects the User source and does not overwrite.
        let mut user_owned_empty = Session::new_with_id(
            SessionId::new_v4(),
            &ocean_protocol::Model::anthropic_claude_sonnet_4_6(),
        );
        user_owned_empty.title_source = Some(TitleSource::User);
        user_owned_empty.ensure_title("auto candidate");
        assert_eq!(user_owned_empty.title, None);
        assert_eq!(user_owned_empty.title_source, Some(TitleSource::User));
    }

    #[test]
    fn continuation_session_inherits_parent_title_and_source() {
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();

        // Auto-titled parent.
        let mut auto_parent = Session::new_with_id(SessionId::new_v4(), &model);
        auto_parent.ensure_title("refactor scheduler loop");
        let mut auto_child = Session::new_continuation(SessionId::new_v4(), &auto_parent);
        assert_eq!(auto_child.title.as_deref(), Some("refactor scheduler loop"));
        assert_eq!(auto_child.title_source, Some(TitleSource::Auto));
        auto_child.ensure_title(
            "<!--earlier-->\nThis chat moved to a fresh session.\n<!--/earlier-->\n\ncontinue",
        );
        assert_eq!(auto_child.title.as_deref(), Some("refactor scheduler loop"));
        assert_eq!(auto_child.title_source, Some(TitleSource::Auto));

        // User-titled parent.
        let mut user_parent = Session::new_with_id(SessionId::new_v4(), &model);
        user_parent.set_user_title("Q4 launch blockers");
        let mut user_child = Session::new_continuation(SessionId::new_v4(), &user_parent);
        assert_eq!(user_child.title.as_deref(), Some("Q4 launch blockers"));
        assert_eq!(user_child.title_source, Some(TitleSource::User));
        user_child.ensure_title("follow up");
        assert_eq!(user_child.title.as_deref(), Some("Q4 launch blockers"));
        assert_eq!(user_child.title_source, Some(TitleSource::User));

        // Untitled empty parent leaves child untitled.
        let empty_parent = Session::new_with_id(SessionId::new_v4(), &model);
        let empty_child = Session::new_continuation(SessionId::new_v4(), &empty_parent);
        assert_eq!(empty_child.title, None);
        assert_eq!(empty_child.title_source, None);
    }

    #[test]
    fn session_display_title_strips_preamble_from_legacy_titles_and_messages() {
        // Legacy persisted title that captured the preamble before stripping existed.
        let s = session_with(
            Some("<!--earlier-->\nThis chat moved to a fresh session.\n<!--/earlier-->\n\nfix the build"),
            "ignored",
        );
        assert_eq!(session_display_title(&s), "fix the build");

        // Legacy persisted title truncated inside the preamble falls back to the
        // full first user message and recovers the real user text.
        let truncated_legacy = session_with(
            Some("<!--earlier--> This chat never ends; it moved to a fresh session. The…"),
            "[WEB] <!--earlier-->\nThis chat never ends; it moved to a fresh session.\n\nJohn: hi\n<!--/earlier-->\n\nfix the build",
        );
        assert_eq!(session_display_title(&truncated_legacy), "fix the build");

        // Legacy untitled session with a continuation-prefixed first user message.
        let untitled_legacy = session_with(
            None,
            "[TUI] This chat moved to a fresh session.\n\nship the hotfix",
        );
        assert_eq!(session_display_title(&untitled_legacy), "ship the hotfix");
    }

    #[test]
    fn title_source_round_trips_and_defaults_for_legacy_sessions() {
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();

        // Auto source round-trips as `"auto"`.
        let mut auto_session = Session::new_with_id(SessionId::new_v4(), &model);
        auto_session.ensure_title("auto label");
        let auto_json = serde_json::to_string(&auto_session).expect("serialize auto");
        assert!(auto_json.contains(r#""title_source":"auto""#));
        let auto_back: Session = serde_json::from_str(&auto_json).expect("deserialize auto");
        assert_eq!(auto_back.title.as_deref(), Some("auto label"));
        assert_eq!(auto_back.title_source, Some(TitleSource::Auto));

        // User source round-trips as `"user"`.
        let mut user_session = Session::new_with_id(SessionId::new_v4(), &model);
        user_session.set_user_title("user label");
        let user_json = serde_json::to_string(&user_session).expect("serialize user");
        assert!(user_json.contains(r#""title_source":"user""#));
        let user_back: Session = serde_json::from_str(&user_json).expect("deserialize user");
        assert_eq!(user_back.title.as_deref(), Some("user label"));
        assert_eq!(user_back.title_source, Some(TitleSource::User));

        // Legacy JSON with a title and no title_source reads as `user` and is
        // protected from `ensure_title`.
        let legacy_titled = serde_json::json!({
            "id": SessionId::new_v4(),
            "created_ms": 1,
            "updated_ms": 2,
            "model": "m",
            "provider": "p",
            "messages": [],
            "title": "Legacy saved title"
        });
        let mut parsed_titled: Session =
            serde_json::from_value(legacy_titled).expect("parse legacy titled");
        assert_eq!(parsed_titled.title.as_deref(), Some("Legacy saved title"));
        assert_eq!(parsed_titled.title_source, Some(TitleSource::User));
        parsed_titled.ensure_title("overwrite attempt");
        assert_eq!(parsed_titled.title.as_deref(), Some("Legacy saved title"));
        assert_eq!(parsed_titled.title_source, Some(TitleSource::User));

        // Legacy JSON with no title and no title_source leaves title_source unset.
        let legacy_untitled = serde_json::json!({
            "id": SessionId::new_v4(),
            "created_ms": 1,
            "updated_ms": 2,
            "model": "m",
            "provider": "p",
            "messages": []
        });
        let parsed_untitled: Session =
            serde_json::from_value(legacy_untitled).expect("parse legacy untitled");
        assert_eq!(parsed_untitled.title, None);
        assert_eq!(parsed_untitled.title_source, None);
        let reencoded = serde_json::to_string(&parsed_untitled).expect("re-serialize untitled");
        assert!(!reencoded.contains("title_source"));
    }

    fn child_session() -> Session {
        Session::new_with_route(
            SessionId::new_v4(),
            "child-model".into(),
            "child-provider".into(),
        )
    }

    #[test]
    fn inherit_title_continuation_copies_parent_fields_and_given_route() {
        let mut parent = session_with(Some("parent title"), "hello");
        parent.workspace_root = Some("/ws".into());
        parent.cwd = Some("/ws/sub".into());
        parent.git_branch = Some("feature".into());
        parent.git_commit = Some("abc123".into());
        parent.client_type = Some("tui".into());
        let id = SessionId::new_v4();
        let child = Session::new_continuation_with_route(
            id,
            "route-model".into(),
            "route-provider".into(),
            &parent,
        );
        assert_eq!(child.id, id);
        assert_eq!(child.model, "route-model");
        assert_eq!(child.provider, "route-provider");
        assert_eq!(child.workspace_root.as_deref(), Some("/ws"));
        assert_eq!(child.cwd.as_deref(), Some("/ws/sub"));
        assert_eq!(child.git_branch.as_deref(), Some("feature"));
        assert_eq!(child.git_commit.as_deref(), Some("abc123"));
        assert_eq!(child.client_type.as_deref(), Some("tui"));
        assert_eq!(child.title.as_deref(), Some("parent title"));
    }

    #[test]
    fn inherit_title_keeps_existing_user_title() {
        let mut parent = session_with(Some("parent title"), "hello");
        parent.title_source = Some(TitleSource::Auto);
        let mut child = child_session();
        child.set_user_title("mine");
        child.inherit_title_from(&parent);
        assert_eq!(child.title.as_deref(), Some("mine"));
        assert_eq!(child.title_source, Some(TitleSource::User));
    }

    #[test]
    fn inherit_title_trims_parent_title_and_keeps_its_source() {
        let mut parent = session_with(Some("  padded title \n"), "hello");
        parent.title_source = Some(TitleSource::Auto);
        let mut child = child_session();
        child.inherit_title_from(&parent);
        assert_eq!(child.title.as_deref(), Some("padded title"));
        assert_eq!(child.title_source, Some(TitleSource::Auto));
    }

    #[test]
    fn inherit_title_defaults_missing_parent_source_to_user() {
        let mut parent = session_with(Some("legacy title"), "hello");
        parent.title_source = None;
        let mut child = child_session();
        child.inherit_title_from(&parent);
        assert_eq!(child.title.as_deref(), Some("legacy title"));
        assert_eq!(child.title_source, Some(TitleSource::User));
    }

    #[test]
    fn inherit_title_blank_parent_title_derives_from_parent() {
        let mut parent = session_with(Some("   \t "), "derive from first message");
        parent.title_source = Some(TitleSource::User);
        let mut child = child_session();
        child.inherit_title_from(&parent);
        let derived = session_display_title(&parent);
        assert_eq!(derived, "derive from first message");
        assert_eq!(child.title.as_deref(), Some(derived.as_str()));
        assert_eq!(child.title_source, Some(TitleSource::Auto));
    }
}

/// TASK-50: the persisted user message body carries the fully composed prompt the
/// model saw (surface flag + injected steering blocks + the user's words). The
/// read-side transcript projections must render the user's words alone — the
/// injected advisory/guidance preamble must not leak into product user bubbles.
#[cfg(test)]
mod body_strip_tests {
    use super::*;

    /// The advisory header in saved chats of earlier versions; the body strip
    /// anchors on its `Longhouse consult (advisory` prefix.
    const LONGHOUSE_MARKER: &str =
        "Longhouse consult (advisory — relevant skills/SOPs for this turn; \
         recommendations only, not granted capabilities; you still route every \
         action through the normal permission gates):";
    /// The real daemon operator-guidance header (see `render_turn_guidance`).
    const GUIDANCE_MARKER: &str = "Operator guidance for this turn:";
    /// The real daemon folder-as-agent sentinels (see `compose_folder_agent_prompt`).
    const FOLDER_AGENT_HEADER: &str = "[folder-agent instructions]";
    const FOLDER_AGENT_FOOTER: &str = "[end folder-agent instructions]";
    /// The real daemon `## Browser context` header + fixed description line (see
    /// `apply_browser_context`); the body strip anchors on this exact two-line prefix.
    const BROWSER_MARKER: &str =
        "## Browser context\nThe operator's browser surface reported this live state:";
    /// The real Fix-3 surface-switch notice for a TUI→WEB switch (see
    /// `compose_surface_switch_notice` in ocean-agent's `lib.rs`); emitted AHEAD of
    /// the flag and terminated by `]\n`. The body strip anchors on its rigid lead-in.
    const SURFACE_SWITCH_NOTICE: &str = "[surface switch: the user is now messaging you via \
        [WEB] (was [TUI]). Adjust your rendering and tone to this surface.]\n";

    fn user_and_reply(bodies: &[&str]) -> Session {
        let mut s = Session::new_with_id(
            SessionId::new_v4(),
            &ocean_protocol::Model::anthropic_claude_sonnet_4_6(),
        );
        let mut messages = Vec::new();
        for body in bodies {
            messages.push(Message::user_text(*body));
            messages.push(Message::Assistant(AssistantMessage {
                content: vec![Content::text("ok")],
                api: "messages".into(),
                provider: "fake".into(),
                model: "fake".into(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                native_run: None,
                timestamp: 1,
            }));
        }
        s.messages = messages;
        s
    }

    fn user_texts(detail: &SessionDetail) -> Vec<String> {
        detail
            .transcript
            .iter()
            .filter(|e| e.role == "user")
            .map(|e| e.text.clone())
            .collect()
    }

    /// The reported bug: a real composed body (surface flag, then Longhouse
    /// advisory, then the user's words) renders in the detail projection as the
    /// user's words alone. Reaching the advisory requires the flag strip first
    /// (the advisory is never leading), exactly as the session-label derivation
    /// does.
    #[test]
    fn legacy_multi_paragraph_longhouse_block_is_peeled_up_to_the_next_layer() {
        let body = format!(
            "[?] {LONGHOUSE_MARKER}\n- Agent Memory Systems — Memory is the cornerstone.\n\n\
             Key insight: retrieval.\n- Color Theory — Great color work.\n\n\
             It is invisible.\n\n{FOLDER_AGENT_HEADER}\n# Foreman\n\nbe brief\n\
             {FOLDER_AGENT_FOOTER}\n\nstop the harbor job"
        );
        assert_eq!(strip_injected_turn_prep(&body), "stop the harbor job");
        let guided =
            format!("{LONGHOUSE_MARKER}\n- s — a\n\nb\n\n{GUIDANCE_MARKER}\n- terse\n\nship it");
        assert_eq!(strip_injected_turn_prep(&guided), "ship it");
    }

    #[test]
    fn detail_transcript_strips_flag_and_longhouse_from_user_body() {
        let composed =
            format!("[WEB] {LONGHOUSE_MARKER}\n- some-skill\n\nfix the flaky parser test");
        let detail = session_detail(user_and_reply(&[&composed]));
        assert_eq!(user_texts(&detail), vec!["fix the flaky parser test"]);
    }

    /// The advisory is injected on EVERY turn, so every user body is stripped,
    /// not just the first.
    #[test]
    fn detail_transcript_strips_every_user_turn() {
        let first = format!("[WEB] {LONGHOUSE_MARKER}\n- s\n\nfirst question");
        let second = format!("[WEB] {LONGHOUSE_MARKER}\n- s\n\nsecond question");
        let detail = session_detail(user_and_reply(&[&first, &second]));
        assert_eq!(
            user_texts(&detail),
            vec!["first question", "second question"]
        );
    }

    /// A body with no injected prefix at all is byte-identical (no false strips).
    #[test]
    fn detail_transcript_leaves_unadorned_body_byte_identical() {
        let plain = "just fix the bug, there is no advisory or flag here";
        let detail = session_detail(user_and_reply(&[plain]));
        assert_eq!(user_texts(&detail), vec![plain]);
    }

    /// Exact-prefix anchoring: genuine user text that merely MENTIONS the
    /// advisory marker mid-line (e.g. asking about a log line) is not mangled —
    /// only a body that OPENS with the marker (after the flag) is stripped.
    #[test]
    fn detail_transcript_preserves_midline_marker_mention() {
        let body = "[WEB] why does the log say \"Longhouse consult (advisory\" on cold start?";
        let detail = session_detail(user_and_reply(&[body]));
        // The flag is peeled (injected metadata), but the user's words — marker
        // mention and all — survive intact.
        assert_eq!(
            user_texts(&detail),
            vec!["why does the log say \"Longhouse consult (advisory\" on cold start?"]
        );
    }

    /// A flag-only body (consult opted out / empty) still drops the flag to the
    /// user's words.
    #[test]
    fn strip_peels_flag_only_body() {
        assert_eq!(
            strip_injected_turn_prep("[TUI] just a normal prompt"),
            "just a normal prompt"
        );
    }

    /// The operator-guidance block is marker-anchored and cleanly `\n\n`-bounded,
    /// so a standalone guidance body strips to the user's words.
    #[test]
    fn strip_peels_operator_guidance_block() {
        let body = format!("[TUI] {GUIDANCE_MARKER}\n- be terse\n\nship the release");
        assert_eq!(strip_injected_turn_prep(&body), "ship the release");
    }

    /// Stacked layers peel in one call: flag, then the Longhouse advisory, then
    /// the operator-guidance block (their real agent_turn stacking order), down
    /// to the user's words.
    #[test]
    fn strip_peels_stacked_flag_longhouse_and_guidance() {
        let body = format!(
            "[WEB] {LONGHOUSE_MARKER}\n- skill-a\n\n{GUIDANCE_MARKER}\n- terse\n\nland the migration"
        );
        assert_eq!(strip_injected_turn_prep(&body), "land the migration");
    }

    /// A body with no known marker is returned byte-for-byte, including one that
    /// opens with a NON-flag bracket token (`[TODO] …`).
    #[test]
    fn strip_leaves_non_marker_bodies_unchanged() {
        assert_eq!(
            strip_injected_turn_prep("[TODO] wire up the button"),
            "[TODO] wire up the button"
        );
        assert_eq!(strip_injected_turn_prep("plain words"), "plain words");
    }

    /// TASK-54: a standalone folder-as-agent block — whose instructions body has
    /// its OWN internal blank line — strips to the user's words. The sentinel
    /// frame (not a `\n\n` terminator) bounds it, so the blank line inside the
    /// instructions does not truncate the peel early.
    #[test]
    fn strip_peels_folder_agent_block() {
        let body = format!(
            "[TUI] {FOLDER_AGENT_HEADER}\nYou are the deploy agent.\n\nFollow the runbook.\n\
             {FOLDER_AGENT_FOOTER}\n\nship it"
        );
        assert_eq!(strip_injected_turn_prep(&body), "ship it");
    }

    /// TASK-54: a standalone `## Browser context` block strips to the user's
    /// words now that the layer carries no internal blank line.
    #[test]
    fn strip_peels_browser_context_block() {
        let body = format!(
            "[TAURI] {BROWSER_MARKER}\n- Active tab: A Post (https://x)\n\nsummarize this page"
        );
        assert_eq!(strip_injected_turn_prep(&body), "summarize this page");
    }

    /// TASK-54: every optional layer stacked in the daemon's front-to-back order
    /// (flag, browser, longhouse, folder-agent, guidance) peels in one call down
    /// to the user's words.
    #[test]
    fn strip_peels_all_layers_stacked() {
        let body = format!(
            "[WEB] {BROWSER_MARKER}\n- Active tab: A (https://a)\n\n\
             {LONGHOUSE_MARKER}\n- skill-a\n\n\
             {FOLDER_AGENT_HEADER}\nBe the deploy agent.\n\nRun the runbook.\n{FOLDER_AGENT_FOOTER}\n\n\
             {GUIDANCE_MARKER}\n- terse\n\nland the migration"
        );
        assert_eq!(strip_injected_turn_prep(&body), "land the migration");
    }

    /// TASK-54: order tolerance — the two new layers still strip when the layers
    /// that would normally precede them (browser/longhouse) are absent.
    #[test]
    fn strip_peels_new_layers_when_optional_layers_absent() {
        // Folder-agent directly under the flag (no browser/longhouse ahead of it).
        let folder =
            format!("[TUI] {FOLDER_AGENT_HEADER}\ndeploy agent\n{FOLDER_AGENT_FOOTER}\n\ndo it");
        assert_eq!(strip_injected_turn_prep(&folder), "do it");
        // Browser directly under the flag, followed straight by guidance.
        let browser = format!(
            "[TAURI] {BROWSER_MARKER}\n- Active tab: A (https://a)\n\n{GUIDANCE_MARKER}\n- terse\n\ngo"
        );
        assert_eq!(strip_injected_turn_prep(&browser), "go");
    }

    /// TASK-54: user text that merely resembles the new markers is NOT stripped.
    /// A bare `## Browser context` heading (without the fixed description line)
    /// and an unclosed `[folder-agent instructions]` header are left byte-for-byte.
    #[test]
    fn strip_leaves_coincidental_new_marker_text_unchanged() {
        // Bare heading, no description line -> not the browser anchor.
        let heading = "## Browser context is a feature I want\n\nplease scope it";
        assert_eq!(strip_injected_turn_prep(heading), heading);
        // Header present but no matching footer sentinel -> not a folder block.
        let no_footer = format!("{FOLDER_AGENT_HEADER}\nwhat does this marker mean?");
        assert_eq!(strip_injected_turn_prep(&no_footer), no_footer);
    }

    /// TASK-54: stripping is idempotent — peeling an already-stripped body (or the
    /// fully-stacked body twice) yields the same result as one pass.
    #[test]
    fn strip_is_idempotent_across_new_layers() {
        let body = format!(
            "[WEB] {BROWSER_MARKER}\n- Active tab: A (https://a)\n\n\
             {FOLDER_AGENT_HEADER}\ndeploy\n{FOLDER_AGENT_FOOTER}\n\nship it"
        );
        let once = strip_injected_turn_prep(&body).to_string();
        assert_eq!(once, "ship it");
        assert_eq!(strip_injected_turn_prep(&once), once);
    }

    /// TASK-65: the original operator-reported defect — a surface-switch notice
    /// LEADS the body ahead of the flag (`{notice}[WEB] {prompt}`) and must peel
    /// down to the user's words, notice AND flag gone.
    #[test]
    fn strip_peels_leading_surface_switch_notice_and_flag() {
        let body = format!("{SURFACE_SWITCH_NOTICE}[WEB] cwd?");
        assert_eq!(strip_injected_turn_prep(&body), "cwd?");
    }

    /// TASK-65: the notice peels FIRST even when stacked ahead of every TASK-54
    /// layer (notice, then flag, browser, longhouse, folder-agent, guidance) in
    /// one call, down to the user's words.
    #[test]
    fn strip_peels_surface_switch_notice_above_full_stack() {
        let body = format!(
            "{SURFACE_SWITCH_NOTICE}[WEB] {BROWSER_MARKER}\n- Active tab: A (https://a)\n\n\
             {LONGHOUSE_MARKER}\n- skill-a\n\n\
             {FOLDER_AGENT_HEADER}\nBe the deploy agent.\n\nRun the runbook.\n{FOLDER_AGENT_FOOTER}\n\n\
             {GUIDANCE_MARKER}\n- terse\n\nland the migration"
        );
        assert_eq!(strip_injected_turn_prep(&body), "land the migration");
    }

    /// TASK-65: a body with no notice (the common no-switch turn) is unaffected —
    /// the flag-only peel still yields the user's words.
    #[test]
    fn strip_leaves_notice_absent_body_unchanged() {
        assert_eq!(strip_injected_turn_prep("[WEB] cwd?"), "cwd?");
    }

    /// TASK-65 false-positive guard: user text that merely MENTIONS a surface
    /// switch mid-message, or opens with a `[surface switch` token that is not the
    /// full rigid clause, is left byte-for-byte (only the genuine flag is peeled).
    #[test]
    fn strip_leaves_coincidental_surface_switch_text_unchanged() {
        // Mid-message mention: only the leading flag comes off; the words stay.
        assert_eq!(
            strip_injected_turn_prep("[TUI] here's a surface switch idea for the composer"),
            "here's a surface switch idea for the composer"
        );
        // Opens with `[surface switch` but not the full anchor clause -> untouched.
        let short = "[surface switch] what does that toggle do?";
        assert_eq!(strip_injected_turn_prep(short), short);
        // Full anchor clause but no `]\n` terminator (single-line user prose) ->
        // untouched: the notice is always its own line, so a terminator is required.
        let no_terminator = "[surface switch: the user is now messaging you via [the app]";
        assert_eq!(strip_injected_turn_prep(no_terminator), no_terminator);
    }

    /// TASK-65: stripping the notice-led body is idempotent.
    #[test]
    fn strip_surface_switch_notice_is_idempotent() {
        let body = format!("{SURFACE_SWITCH_NOTICE}[WEB] cwd?");
        let once = strip_injected_turn_prep(&body).to_string();
        assert_eq!(once, "cwd?");
        assert_eq!(strip_injected_turn_prep(&once), once);
    }
}

#[cfg(test)]
mod git_probe_tests {
    use super::*;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn missing_workspace_falls_back_without_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("deleted-worktree");
        assert_eq!(workspace_root(&missing), missing);
        assert_eq!(probe_git(&missing), (None, None));
    }

    #[test]
    fn real_git_workspace_and_metadata_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            assert!(Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .status()
                .unwrap()
                .success());
        };
        run(&["init", "-b", "probe-test"]);
        run(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "test",
        ]);
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        assert_eq!(workspace_root(&nested), dir.path().canonicalize().unwrap());
        let (branch, commit) = probe_git(&nested);
        assert_eq!(branch.as_deref(), Some("probe-test"));
        assert!(commit.is_some());
        run(&["checkout", "--detach"]);
        assert_eq!(probe_git(&nested), (None, commit));
    }

    #[cfg(unix)]
    #[test]
    fn hung_git_is_killed_and_reaped_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let mut command = Command::new("sh");
        // exec keeps the recorded PID on the hung process; no orphan sleep.
        command
            .arg("-c")
            .arg("echo $$ > \"$1\"; exec sleep 60")
            .arg("git-probe-test")
            .arg(&pid_file);
        let started = Instant::now();
        assert_eq!(
            git_output_with_timeout(&mut command, Duration::from_millis(200)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        let pid = std::fs::read_to_string(pid_file).unwrap();
        assert!(!Command::new("kill")
            .arg("-0")
            .arg(pid.trim())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success());
    }

    #[cfg(unix)]
    #[test]
    fn output_is_trimmed_and_empty_or_failed_probes_are_ignored() {
        for (script, expected) in [
            ("printf '  main\\n'", Some("main")),
            ("printf '  \\n'", None),
            ("printf main; exit 1", None),
        ] {
            let mut command = Command::new("sh");
            command.arg("-c").arg(script);
            assert_eq!(
                git_output_with_timeout(&mut command, GIT_PROBE_TIMEOUT).as_deref(),
                expected
            );
        }
        let mut absent = Command::new("/nonexistent/ocean-test-git");
        assert_eq!(
            git_output_with_timeout(&mut absent, GIT_PROBE_TIMEOUT),
            None
        );
    }
}
