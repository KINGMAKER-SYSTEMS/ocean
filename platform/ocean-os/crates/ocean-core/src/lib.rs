//! Shared protocol types for Ocean daemon clients.

use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub mod clients;
pub mod extensions;
mod inspect;
mod permission;
mod permission_card;
pub mod private_files;
pub mod redact;
pub mod speech;
pub mod usage;
pub mod usage_answers;
pub mod wake;

pub use inspect::*;
pub use permission::{permission_answer, permission_details, PermissionDetail, ALWAYS_ALLOWED};
pub use permission_card::{always_allow, permission_card, CardLine, CardLineKind, PermissionCard};

/// Stable identifier for a streamed event.
pub type EventId = Uuid;

/// Stable identifier for a permission approval item.
pub type PermissionId = Uuid;

/// Stable identifier for a request.
pub type RequestId = Uuid;

/// Stable identifier for a session.
pub type SessionId = Uuid;

/// Health payload returned by `GET /health`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub ok: bool,
    pub service: String,
    pub version: String,
    pub backend: String,
    /// Count of call-transcript writes the daemon ultimately DROPPED after its
    /// bounded persistence retry (OCEAN-255). Best-effort transcript persistence
    /// never stalls the live rail, so a sustained store failure would otherwise be
    /// invisible; surfacing the running total here makes silent data-loss
    /// observable (poll it; a climbing value means transcripts are being lost).
    /// `0` on a healthy daemon. Defaulted on deserialize so older clients/payloads
    /// that predate the field still parse.
    #[serde(default)]
    pub persist_failures_total: u64,
    /// Count of background registry-GC sweeps the daemon has seen FAIL (OCEAN-371).
    /// Each sweep runs on its own task so a panic (e.g. a poisoned lock) is caught
    /// rather than killing the GC loop; a dead/failing GC loop leaks the request and
    /// permission registries unbounded while only emitting logs. Surfacing the
    /// running total here (and as `ocean_gc_failures_total` on `GET /metrics`) makes
    /// a self-perpetuating GC failure observable. `0` on a healthy daemon; a
    /// climbing value means GC is failing and memory is leaking. Defaulted on
    /// deserialize so older clients/payloads that predate the field still parse.
    #[serde(default)]
    pub gc_failures_total: u64,
}

/// Lifecycle state for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    #[default]
    Queued,
    Running,
    WaitingForPermission,
    Cancelling,
    Cancelled,
    Completed,
    Errored,
}

impl RequestState {
    /// Returns true when no later request-control action should mutate this state.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            RequestState::Cancelled | RequestState::Completed | RequestState::Errored
        )
    }

    /// Returns true when a client cancellation request can be accepted.
    pub fn is_cancellable(self) -> bool {
        matches!(
            self,
            RequestState::Queued
                | RequestState::Running
                | RequestState::WaitingForPermission
                | RequestState::Cancelling
        )
    }
}

/// An image attached to a prompt/turn (OCEAN-115). Mirrors
/// `ocean_agent_sdk::TurnImage` but lives here so `ocean-core` stays free of an
/// `ocean-protocol` dependency (same reasoning as [`TokenUsage`]). The agent
/// layer converts each entry into a `Content::Image` block on the first user
/// message of the turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptImage {
    /// MIME type, e.g. `"image/png"`.
    pub mime_type: String,
    /// base64-encoded bytes, or a `data:<mime>;base64,...` URL.
    pub data: String,
}

/// Payload for the deprecated `POST /v1/prompt`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptRequest {
    pub prompt: String,
    /// Optional images for this turn (OCEAN-115). Emitted as `Content::Image`
    /// blocks on the first user message. Defaults to none for back-compat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<PromptImage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Resume/create policy when `session_id` is supplied but no such session
    /// exists. `false` (default) = strict: error rather than silently starting
    /// a fresh transcript under that id (which masks stale-client-id bugs).
    /// `true` = create a new session with that id (explicit "reserve this id").
    #[serde(default)]
    pub create_if_missing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub yolo: bool,
    #[serde(default)]
    pub cwd: String,
    /// The project this turn belongs to. When set, the daemon resolves the
    /// project's `workspace_root` and uses it as the working directory if `cwd`
    /// is empty — so a thin client can steer by project id without re-resolving
    /// paths. See [`Project`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Names the client that sent the turn, so the agent can tailor responses.
    /// [`clients::CLIENTS`] lists the names Ocean knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_type: Option<String>,
    /// Per-turn secret binding the permission gate to THIS submitter (OCEAN-185,
    /// P0). The client mints a high-entropy token and sends it here; the daemon
    /// stores it on the turn and on every `PermissionRequest` the turn raises, but
    /// NEVER echoes it on the unauthenticated `/v1/events` SSE broadcast. The
    /// decision POST (`/v1/permissions/{id}/decision`) must present the same token
    /// or the daemon returns 403. This closes the permission-gate bypass where any
    /// localhost page could sniff the broadcast `permission_id` and approve a gated
    /// tool. `None` (legacy clients) leaves the turn's gate unbound — see the
    /// daemon's decision handler for the enforcement policy. Use
    /// [`mint_decision_token`] to generate one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_token: Option<String>,
}

/// Stable id for a [`Project`].
pub type ProjectId = Uuid;

/// Per-project configuration. All optional — a project can be just a named
/// directory, or carry preferences the daemon applies to its sessions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectConfig {
    /// Preferred model for this project. Applied only when nothing higher in the
    /// precedence chain is set — `OCEAN_MODEL` env and the operator's last
    /// interactive pick both win over it (last-picked-wins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// If set, restricts which tools sessions in this project may use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<Vec<String>>,
}

/// A named, directory-bound workspace. Sessions belong to whichever project owns
/// the directory they bind to (a project's sessions = the sessions in its
/// `workspace_root` bucket — the existing per-workspace session store).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    /// The canonical directory this project is bound to.
    pub workspace_root: String,
    #[serde(default)]
    pub config: ProjectConfig,
    pub created_ms: i64,
    pub updated_ms: i64,
    /// Nobody registered it: it is the Git repository of some chats. Registering
    /// its folder puts a project with an id of its own in its place.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub implicit: bool,
}

/// Response for `GET /v1/projects`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectsResponse {
    pub ok: bool,
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Pagination cursor for the next page (OCEAN-250): replay as `?cursor=` to
    /// fetch the following page. `None` when this page reached the end of the
    /// list. Additive — older clients that ignore it still get a bounded page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Whether at least one more project exists beyond this page (OCEAN-250).
    #[serde(default)]
    pub has_more: bool,
}

/// Response for single-project endpoints (`POST`/`GET`/`PATCH /v1/projects[/{id}]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Project>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn default_prompt_stop_reason() -> String {
    "unknown".into()
}

/// Response payload for `POST /v1/prompt`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    #[serde(default = "default_prompt_stop_reason")]
    pub stop_reason: String,
    /// Total provider model rounds executed during this turn. Where the request limits
    /// them with `max_turns`, each step of a native CLI is one.
    #[serde(default)]
    pub model_rounds: u32,
    pub wall_ms: u64,
    pub stdout: String,
    pub stderr: String,
    /// Terminal failure, captured before formatting the legacy stderr transcript.
    #[serde(skip)]
    pub terminal_error: Option<String>,
    #[serde(default)]
    pub cwd: String,
    /// Real provider token usage for the turn (input/output/cache/total),
    /// summed across rounds. Zero when the provider reported none.
    #[serde(default)]
    pub usage: TokenUsage,
    /// Bounded, secret-free rendering of the tool calls the primary agent made
    /// this turn, for the daemon's post-turn advisor observer (OMP/AD01). Empty
    /// when the turn ran no tools. Internal to the daemon: it is skipped on the
    /// wire and older clients simply never see it.
    #[serde(default, skip_serializing)]
    pub tool_activity: String,
}

impl PromptResponse {
    pub fn failure_message(&self) -> &str {
        self.terminal_error.as_deref().unwrap_or(&self.stderr)
    }

    /// What may be saved about a failure: the kind, and the HTTP status of a
    /// provider's refusal, but never the body the provider sent.
    pub fn saved_failure(&self) -> Option<String> {
        if self.ok {
            return None;
        }
        Some(match self.code {
            Some(code) if self.stop_reason == "provider_rejected" => {
                format!("provider returned an error (status {code})")
            }
            _ => self.stop_reason.clone(),
        })
    }

    /// The stop reason that a [`Self::saved_failure`] came from.
    pub fn saved_stop_reason(failure: &str) -> &str {
        if failure.starts_with("provider returned an error (status ") {
            "provider_rejected"
        } else {
            failure
        }
    }
}

/// Response payload for `POST /v1/sessions/{id}/compact`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactResponse {
    pub ok: bool,
    pub session_id: SessionId,
    pub wall_ms: u64,
    /// How many messages the model now reads as a summary. All of them stay
    /// saved. `0` on failure and on the "nothing to compact" no-op.
    #[serde(default)]
    pub elided_messages: u64,
    /// Why it failed or did nothing. After a summary, a line about each hook that
    /// failed.
    pub stderr: String,
    /// Authoritative visible transcript captured by the successful/no-op
    /// compaction while the per-session operation lease was still held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<SessionSyncSnapshot>,
    /// Replay anchor captured before the synchronized mutation/read. Clients
    /// replace from `sync`, then replay strictly after this opaque boot-local id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<SessionEventFence>,
}

/// Opaque boot-local cursor into the daemon's agent-event replay ring.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEventFence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<Uuid>,
}

pub const SESSION_SYNC_MAX_VISIBLE_MESSAGES: usize = 512;
pub const SESSION_SYNC_MAX_VISIBLE_TEXT_BYTES: usize = 1024 * 1024;

/// Bounded public session state used by compaction and refresh-only sync. Raw
/// provider messages, tool arguments/results, image metadata, and thinking are
/// deliberately absent; `transcript` contains visible `Content::Text` only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSyncSnapshot {
    pub session_id: SessionId,
    pub model: String,
    pub provider: String,
    /// Monotonic persisted model-config revision. Legacy sessions begin at 0.
    #[serde(default)]
    pub config_revision: u64,
    #[serde(default)]
    pub transcript: Vec<SessionTranscriptEntry>,
    /// Visible user/assistant rows omitted from the front by response bounds.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub truncated_messages: u64,
    /// UTF-8 bytes omitted from the oldest retained visible row when one row
    /// alone exceeded the response text budget.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub truncated_text_bytes: u64,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// Response for the refresh-only session synchronization route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSyncResponse {
    pub ok: bool,
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SessionSyncSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<SessionEventFence>,
    /// With `?limit=`: the session at the fence as clients show it, with its tool
    /// calls, bounded as `GET /v1/sessions/{id}?limit=` bounds it. With
    /// `?running=true` an answer that the session has an active operation has it
    /// too, and the fence: what the turn finished so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<Box<SessionDetail>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Stable cause for an agent SSE reset-required signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentReplayGapCode {
    MalformedAnchor,
    AnchorUnavailable,
    LiveLag,
}

/// Typed reset-required payload emitted when an agent SSE replay anchor is
/// malformed, unknown/evicted, or a live receiver lags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentReplayGap {
    pub code: AgentReplayGapCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_available_event_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newest_available_event_id: Option<Uuid>,
    pub reset_required: bool,
}

/// Token usage for a turn, mirrored from `ocean_protocol::Usage` so `ocean-core`
/// stays free of a protocol dependency. All counts sum across the turn's rounds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub total_tokens: u64,
    /// Provider-reported total token consumption for one provider request: the
    /// final round of a completed turn, or the last completed round of one that
    /// then failed or stopped at its turn limit (see `context_is_floor`). This
    /// is not cumulative turn usage; zero means no authoritative measurement.
    #[serde(default)]
    pub context_tokens: u64,
    /// Context-window capacity of the effective model for this turn.
    #[serde(default)]
    pub context_window: u64,
    /// True when `context_tokens` comes from a turn or continuation that failed
    /// after that request, or that stopped at its turn limit on a tool round.
    /// Tool results saved afterwards are not in it, so it is a floor for the
    /// saved transcript rather than its measured size.
    #[serde(default)]
    pub context_is_floor: bool,
}

/// Summary item returned by `GET /v1/sessions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSummary {
    #[serde(alias = "session_id")]
    pub id: SessionId,
    pub model: String,
    pub turns: u32,
    pub title: String,
    /// Absolute path of the workspace root this session was started from
    /// (git toplevel when available, else the cwd the prompt was issued
    /// from). `None` for legacy pre-binding sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    /// Git branch at the moment the session was created, if cwd was in
    /// a repo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    /// Updated-at epoch ms — used by clients to render relative time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_ms: Option<i64>,
    /// The client the session belongs to, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_type: Option<String>,
    /// Working directory the session ran in, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Count of real user messages in the transcript, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_messages: Option<usize>,
}

/// Shared interactive-session rule for persisted session records (TUI resume
/// picker, session rail, `--continue`, and the daemon):
///
/// - any cwd under a `*/factory/worktrees/*` root is headless regardless of
///   client type or transcript (agent worktree farms flood pickers);
/// - otherwise the client's row in [`clients::CLIENTS`] says whether its chats
///   are interactive; a name without a row is headless;
/// - a missing `client_type` (legacy records) and a name that does not say
///   whose chat it is are interactive only when the transcript carries at
///   least 2 real user messages.
pub fn is_interactive_session(client_type: Option<&str>, user_messages: usize, cwd: &str) -> bool {
    if path_under_factory_worktrees(cwd) {
        return false;
    }
    match clients::client(client_type).kind {
        Some(kind) => kind == SessionKind::Chat,
        None => user_messages >= 2,
    }
}

/// Display-only session category used to group session lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    /// Human-facing sessions: exactly `is_interactive_session`.
    Chat,
    /// AgentsWorld's background chats, and all of its chats from before it
    /// told them apart by name.
    Foreman,
    /// Factory agent worker sessions.
    Factory,
    /// Everything else non-interactive.
    Headless,
}

impl SessionKind {
    pub const ALL: [SessionKind; 4] = [
        SessionKind::Chat,
        SessionKind::Foreman,
        SessionKind::Factory,
        SessionKind::Headless,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SessionKind::Chat => "chat",
            SessionKind::Foreman => "foreman",
            SessionKind::Factory => "factory",
            SessionKind::Headless => "headless",
        }
    }

    pub fn plural_label(self) -> &'static str {
        match self {
            SessionKind::Chat => "Chats",
            SessionKind::Foreman => "Foreman",
            SessionKind::Factory => "Factory",
            SessionKind::Headless => "Headless",
        }
    }
}

/// Where a session lands in a grouped list: its kind plus, for factory
/// sessions under `factory/worktrees/<owner>/<repo>/...`, the `owner/repo`
/// sub-group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGrouping {
    pub kind: SessionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_group: Option<String>,
}

/// Classify a session for grouped display. Never moves or rewrites sessions.
///
/// - `Chat` iff `is_interactive_session` (same arguments);
/// - otherwise `Foreman` when the client's row says so;
/// - otherwise `Factory` when the row says so or the cwd is under
///   `factory/worktrees`, sub-grouped by `owner/repo` when the cwd names them;
/// - everything else is `Headless`.
pub fn classify_session(
    client_type: Option<&str>,
    user_messages: usize,
    cwd: &str,
) -> SessionGrouping {
    let plain = |kind| SessionGrouping {
        kind,
        sub_group: None,
    };
    if is_interactive_session(client_type, user_messages, cwd) {
        return plain(SessionKind::Chat);
    }
    let kind = clients::client(client_type).kind;
    if kind == Some(SessionKind::Foreman) {
        return plain(SessionKind::Foreman);
    }
    let sub_group = factory_owner_repo(cwd);
    if kind == Some(SessionKind::Factory) || path_under_factory_worktrees(cwd) {
        return SessionGrouping {
            kind: SessionKind::Factory,
            sub_group,
        };
    }
    plain(SessionKind::Headless)
}

/// `owner/repo` from the two components after `factory/worktrees` in `cwd`.
fn factory_owner_repo(cwd: &str) -> Option<String> {
    let mut components = Path::new(cwd)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned());
    while let Some(component) = components.next() {
        if component == "factory" {
            if let Some(next) = components.next() {
                if next == "worktrees" {
                    let owner = components.next()?;
                    let repo = components.next()?;
                    return Some(format!("{owner}/{repo}"));
                }
            }
        }
    }
    None
}

/// True when `cwd` sits inside a `factory/worktrees` subtree: its path
/// components contain `factory` immediately followed by `worktrees`.
fn path_under_factory_worktrees(cwd: &str) -> bool {
    let mut components = Path::new(cwd).components();
    while let Some(component) = components.next() {
        if component.as_os_str() == "factory" {
            if let Some(next) = components.next() {
                if next.as_os_str() == "worktrees" {
                    return true;
                }
            }
        }
    }
    false
}

/// Runtime state exposed by `GET /v1/sessions/{id}` for command-center clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRunState {
    Stored,
    Running,
    WaitingForPermission,
    Cancelling,
    Cancelled,
    Completed,
    Errored,
}

/// Lightweight record of an image block present on a transcript entry. Carries
/// only the `mime_type` so clients can render an image-attached badge/placeholder
/// without the (potentially large) base64 payload being inlined into the
/// transcript projection. The raw bytes still live in `SessionDetail::messages`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageMeta {
    pub mime_type: String,
}

/// The `role` of an entry that is one line of Ocean itself, such as a switch to
/// another login. Only a bounded read has them. They are no messages.
pub const NOTICE_ROLE: &str = "notice";

/// One display-ready transcript entry derived from a persisted session message.
///
/// A `user` entry with neither `text` nor `images` is a note the runtime gave
/// the model inside a running turn. It keeps its place in
/// [`SessionDetail::transcript`], where an entry's index is its message's index
/// unless the read was bounded, but it is not a prompt: clients show nothing for
/// it and begin no turn at it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionTranscriptEntry {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_ms: Option<i64>,
    #[serde(default)]
    pub text: String,
    /// Image blocks attached to this turn, by mime_type only (no base64). Empty
    /// for turns with no images. Lets a replaying client show that an image was
    /// attached even though `text` carries visible Text content only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// For a tool result of a bounded read: which call of
    /// [`SessionDetail::tool_context`] it answers. An id does not say it, because
    /// some models number their calls anew in every round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<usize>,
}

/// Stands in the `text` of every call that needed an approval and was denied
/// because Ocean had started the turn by itself, so that a reader can find it.
pub const NOBODY_CAN_APPROVE: &str = "this needs approval, but nobody can give it";

/// Tool-call or tool-result context derived from persisted transcript messages.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionToolContext {
    pub kind: String,
    pub tool_call_id: String,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(default)]
    pub text: String,
}

/// Exact identity and acceptance checkpoint of the latest admitted turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DurableSessionTurn {
    pub request_id: RequestId,
    pub started_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<i64>,
    pub prompt: String,
    /// Number of persisted transcript rows through the accepted user message.
    /// Absent until that message has been durably accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_user_boundary: Option<usize>,
    /// Admission provenance. `None` (and every legacy file) is an ordinary
    /// operator turn. `"room"` marks a Room agent work card, which keeps its
    /// fail-on-restart sweep and is never continued by ordinary restart
    /// recovery, and neither is `"call"`, a turn of a voice call. `"continuation"` marks a turn the daemon itself submitted to
    /// continue an interrupted one, so an interrupted continuation is settled
    /// without scheduling another. `"wake"` marks one that the daemon started
    /// for a result; after a restart it wakes the session again instead. A turn
    /// of a helper is marked `"continuation"` as well: its message decides
    /// whether it goes on, and no Ocean, however old, may go on with it from
    /// here, where nothing says that it only reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Working directory the turn was resolved to at admission. Written with
    /// the marker because the session record only rebinds its own `cwd` when
    /// the runtime executes the turn; a crash in between must not recover in
    /// the previous turn's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Folder-as-agent the turn was admitted with. Its instructions, tool
    /// allowlist and subprocess capabilities live in the rebuilt system
    /// prompt, not in the transcript, so restart continuation needs the name
    /// to re-admit under the same ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// True when `agent` was admitted under the strict dispatch contract
    /// (`require_named_agent`): a continuation must refuse rather than run
    /// with a widened ceiling.
    #[serde(default)]
    pub agent_strict: bool,
    /// The model of a turn admitted with `exact_model`: a continuation runs on
    /// it or fails, whatever model the session itself is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_model: Option<String>,
    /// The model of a turn that chose another one than its session would run on by
    /// itself. A wake runs on it too, until somebody pins the session to a model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The thinking level that the turn asked for, by its name. A turn that goes on
    /// with this one asks for the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// The id of the connected device that sent the turn. A continuation is the
    /// device's work too, and removing the device stops both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// How many wakes in a row the session has had up to this turn, without a word
    /// from anybody.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub wakes: u32,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

impl DurableSessionTurn {
    /// Whether Ocean started it for something that the session waited for.
    pub fn is_wake(&self) -> bool {
        self.origin.as_deref() == Some(TURN_ORIGIN_WAKE)
    }

    /// What a continuation of this turn quotes of its request, and whether that
    /// is all of it: the whole request until its user message is in the
    /// transcript, then only the start of its first line.
    pub fn quoted_request(&self) -> (String, bool) {
        const EXCERPT_CHARS: usize = 280;
        if self.accepted_user_boundary.is_none() {
            return (self.prompt.clone(), true);
        }
        let first_line = self.prompt.lines().next().unwrap_or("").trim();
        (first_line.chars().take(EXCERPT_CHARS).collect(), false)
    }
}

/// Whether a [`SessionGoal`] still steers the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionGoalStatus {
    Active,
    Done,
}

/// The user's goal for one session, in their own words. Stored on the session
/// record and reported by the session-config API; the runtime presents an
/// active goal to the model on every turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGoal {
    pub text: String,
    pub status: SessionGoalStatus,
    pub created_ms: i64,
    pub updated_ms: i64,
}

/// The `goal` value of a session-config `PATCH`: `{"action":"set","text":…}`,
/// `{"action":"complete"}` or `{"action":"clear"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub enum SessionGoalUpdate {
    Set { text: String },
    Complete,
    Clear,
}

/// [`DurableSessionTurn::origin`] of a Room agent work card.
pub const TURN_ORIGIN_ROOM: &str = "room";
/// [`DurableSessionTurn::origin`] of a turn that a voice call waits for. After a
/// restart nobody is on the line any more.
pub const TURN_ORIGIN_CALL: &str = "call";
/// [`DurableSessionTurn::origin`] of a daemon-submitted restart continuation.
pub const TURN_ORIGIN_CONTINUATION: &str = "continuation";
/// [`DurableSessionTurn::origin`] of a turn that Ocean started because something the
/// session waited for had ended.
pub const TURN_ORIGIN_WAKE: &str = "wake";
/// First line of every restart continuation prompt, so the transcript shows
/// plainly that the daemon (not the operator) submitted the turn. Nobody typed
/// such a message, so it does not count as one.
pub const CONTINUATION_MARKER: &str = "[turn continuation after daemon restart]";
/// What a continuation says when it holds the only copy of the request.
pub const CONTINUATION_IN_FULL: &str =
    "The request below was never saved to the transcript, so it is quoted in full.";

/// The restart continuation (#635) the startup sweep owes a session whose
/// ordinary turn it settled as interrupted. Written in the same save that
/// settles the marker, so a daemon that dies before admitting the
/// continuation still finds it on the next boot; consumed when any successor
/// turn is admitted or when the daemon declines to continue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingContinuation {
    /// The interrupted turn's request id: proves the settled marker is this one.
    pub request_id: RequestId,
    /// Working directory the interrupted turn was admitted in.
    pub cwd: String,
    /// Folder-as-agent the interrupted turn ran under, when one applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Whether `agent` was admitted strictly (see
    /// [`DurableSessionTurn::agent_strict`]).
    #[serde(default)]
    pub agent_strict: bool,
    /// The only model that may continue the turn (see
    /// [`DurableSessionTurn::exact_model`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_model: Option<String>,
    /// See [`DurableSessionTurn::thinking_level`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// The connected device whose turn it was (see
    /// [`DurableSessionTurn::device`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Text the continuation quotes: the full interrupted request when its
    /// user message was never saved to the transcript, else a short excerpt.
    pub context: String,
    /// True when `context` is the whole request rather than an excerpt.
    pub full_request: bool,
}

/// Detailed session transcript returned by `GET /v1/sessions/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionDetail {
    #[serde(alias = "session_id")]
    pub id: SessionId,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub model: String,
    pub provider: String,
    /// The model that the operator asked for, when another one started or finished the
    /// last turn. `None` when no reroute occurred.
    /// Its PRESENCE (with `reroute_reason`) signals the reroute — it may EQUAL
    /// `model`, because a rerouted turn that creates the session pins the
    /// requested route; see `effective_model` for what actually ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    /// Clamped reason for a recorded reroute (see `requested_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reroute_reason: Option<String>,
    /// The model that ACTUALLY ran on the most recent turn, recorded separately
    /// from the authoritative `model`/`provider` pin so a failover substitution
    /// is reportable without becoming the session's durable selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_model: Option<String>,
    /// The provider ROUTE that actually ran (e.g. `claude-code`), not the wire
    /// model's protocol provider (`anthropic`) — OAuth routes stay
    /// distinguishable in the report (see `effective_model`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_error: Option<String>,
    /// Cumulative provider model rounds executed across this session, including
    /// rounds whose rows an earlier version of Ocean dropped.
    #[serde(default)]
    pub model_rounds: u32,
    /// Provider model rounds executed during the most recent turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_model_rounds: Option<u32>,
    /// Null until a model Ocean calls itself has answered. An older daemon
    /// leaves it out.
    #[serde(default)]
    pub context: Option<ContextBreakdown>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_turn: Option<DurableSessionTurn>,
    /// Monotonic persisted model-config revision. Legacy sessions begin at 0.
    #[serde(default)]
    pub config_revision: u64,
    pub turns: u32,
    pub title: String,
    pub state: SessionRunState,
    pub resumable: bool,
    #[serde(default)]
    pub active_requests: Vec<RequestId>,
    #[serde(default)]
    pub pending_permissions: Vec<PermissionId>,
    /// Terminal outcomes of mid-turn steers on this session, oldest first,
    /// bounded (the daemon keeps the most recent per session). Additive
    /// (#148): empty on older daemons. The persisted transcript carries no
    /// steer identity, so this ledger is the only authoritative delivery
    /// record a reconnecting client can reconcile pending rows against — by
    /// `steer_id`, never by text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steering: Vec<SteeringOutcome>,
    /// Terminal (finished) request ids for this session, most-recent first,
    /// bounded. Additive (#148): lets a hydration prove a locally-live Stop
    /// target names a turn the daemon already finished. Each id equals the
    /// turn id clients saw in `turn_started`/`turn_finished`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finished_requests: Vec<RequestId>,
    /// For a bounded read (`?limit=`): the message `transcript` begins with.
    /// What comes before it is read with `?before=` this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_start: Option<TranscriptCursor>,
    /// Whether the session holds messages before `transcript_start`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_older: bool,
    #[serde(default)]
    pub transcript: Vec<SessionTranscriptEntry>,
    #[serde(default)]
    pub tool_context: Vec<SessionToolContext>,
    /// For a bounded read: the calls that rendered the components still on
    /// screen from before `transcript_start`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<SessionToolContext>,
    /// Raw persisted messages for clients that need provider-specific detail.
    /// A bounded read leaves them out.
    #[serde(default)]
    pub messages: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
    /// The client this session belongs to ([`clients::chat_client`]), so
    /// clients can render which surface owns it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_type: Option<String>,
    /// Which text about its client the most recent turn gave the agent. `None`
    /// when it gave none, and from daemons that do not record it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_profile: Option<clients::ClientProfile>,
    /// The project that owns this session, derived by mapping the session's
    /// `workspace_root` back to the project that claims that directory
    /// (`projects.json`). `None` when no project is bound to the session's
    /// workspace — sessions remain valid without a project. This is the reverse
    /// of [`Project`] → its sessions: the daemon resolves it on read rather than
    /// storing a project id on the session, so a project that is renamed or
    /// rebound is always reflected without rewriting session files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owning_project: Option<ProjectRef>,
}

/// Names one message of a session's transcript.
///
/// Earlier versions kept only the newest messages of a session, so a row number
/// alone may mean another message than it did. The message's own time finds it
/// again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TranscriptCursor {
    pub row: usize,
    pub timestamp: i64,
}

impl From<TranscriptCursor> for String {
    fn from(cursor: TranscriptCursor) -> Self {
        format!("{}-{}", cursor.row, cursor.timestamp)
    }
}

impl TryFrom<String> for TranscriptCursor {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.split_once('-')
            .and_then(|(row, timestamp)| {
                Some(Self {
                    row: row.parse().ok()?,
                    timestamp: timestamp.parse().ok()?,
                })
            })
            .ok_or("not a transcript cursor")
    }
}

/// A lightweight reference to the [`Project`] a session belongs to: just the
/// stable id and display name, enough for a client to render and link to the
/// project without fetching the full [`Project`] record. Surfaced on [`SessionDetail`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectRef {
    pub id: ProjectId,
    pub name: String,
}

/// The daemon's terminal record for one mid-turn steer
/// (`POST /v1/agent/sessions/{id}/steer`), as exposed on
/// [`SessionDetail::steering`]. A steer the agent loop delivered into the
/// turn is `Delivered`; a steer still waiting when the turn ended (round
/// limit, failure, or reroute) is `Dropped` — the daemon discarded it, and
/// the sender owns re-sending it as a new turn if it still wants it. A
/// client reconciles by `steer_id` only; identical text is never delivery
/// proof (#148).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteeringOutcome {
    /// The daemon-minted id returned by the steer POST and echoed on the
    /// `steering_delivered` event.
    pub steer_id: String,
    /// The turn the steer was bound to (equals the turn/request id clients
    /// saw as the running turn). Lets a client refuse to resolve its row
    /// against another turn's outcome.
    pub turn_id: RequestId,
    pub status: SteeringOutcomeStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteeringOutcomeStatus {
    /// The message landed in the turn's transcript; the model answered it.
    Delivered,
    /// The turn ended without reading it; the daemon discarded it.
    Dropped,
}

impl From<Project> for ProjectRef {
    fn from(p: Project) -> Self {
        Self {
            id: p.id,
            name: p.name,
        }
    }
}

/// Response payload for `GET /v1/sessions/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionDetail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Free-form identifier for a persistent [`Room`] entity (OCEAN-39).
/// Rooms are created dynamically (for example `"ocean-surface-map-fix"`), so
/// their keys are open strings rather than a closed enum.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RoomKey(pub String);

impl RoomKey {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RoomKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// How a room's agents are woken. The data-model half of the collaboration
/// model's trigger policy (OCEAN-39). The pure evaluator understands every
/// flag; each daemon must refuse newly enabled flags whose event source is
/// not wired. All fields default off, so absent/partial legacy policies keep
/// their behavior. Persisted flags are not evidence of runtime admission.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RoomTriggerPolicy {
    /// Wake an agent when it is @-mentioned in the transcript.
    #[serde(default)]
    pub on_mention: bool,
    /// Wake an agent when someone replies in a thread it participates in.
    #[serde(default)]
    pub on_thread_reply: bool,
    /// Wake an agent when a rendered component emits an interaction event.
    /// Runtime support is daemon-owned (see the struct doc).
    #[serde(default)]
    pub on_component_event: bool,
    /// Wake the room's agents when a workspace build fails. Off by default,
    /// so every policy stored before this field existed keeps its behavior.
    #[serde(default)]
    pub on_build_failure: bool,
    /// Wake the room's agents when a workspace CI check comes back red. Off by
    /// default, for the same reason as `on_build_failure`. Deliberately its own
    /// flag rather than a widening of that one: widening would silently change
    /// what a stored `true` means for every room that opted in to build
    /// failures alone.
    #[serde(default)]
    pub on_ci_failure: bool,
    /// Optional cron expression for scheduled wake-ups. `None` = no schedule.
    /// Runtime support is daemon-owned (see the struct doc).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_schedule: Option<String>,
}

/// What a room artifact IS. A conversation produces these; the transcript only
/// records that it happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomArtifactKind {
    /// Something someone agreed to do.
    Task,
    /// Something the room decided, so it does not get re-litigated.
    Decision,
    /// Captured knowledge that is neither a task nor a decision.
    Note,
}

/// Lifecycle of a room artifact. `Dropped` is a tombstone, never a delete —
/// history is append-only and a retracted task must stay explainable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomArtifactState {
    Open,
    Done,
    Dropped,
}

/// A durable, room-scoped artifact: the thing a call actually produces.
///
/// `version` is a compare-and-swap guard. Two people editing the same task
/// during one call is the same race that clobbered a live roster twice in the
/// prior campaign, so a stale write is refused rather than merged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomArtifact {
    pub id: String,
    pub kind: RoomArtifactKind,
    pub title: String,
    pub body: String,
    pub state: RoomArtifactState,
    /// Participant id of whoever created it — human OR agent.
    pub created_by: String,
    pub created_at: String,
    /// Participant id of whoever last changed it.
    pub updated_by: String,
    pub updated_at: String,
    /// The worker an agent author was acting for, snapshotted at write time.
    /// `None` when a human authored directly. Derived server-side; never
    /// accepted from a client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    /// Monotonic per-artifact. A writer must present the version it read.
    pub version: u64,
    /// Room agents that read the room find it in their prompt.
    #[serde(default)]
    pub pinned: bool,
    /// The newest message that the room's summary covers; only a summary has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covers_seq: Option<u64>,
}

/// A file attached to a room: the doc, the spec, the screenshot everybody in
/// the room — and any agent with HTTP access — needs to look at.
///
/// This is METADATA only; the bytes live on disk beside `rooms.db`, keyed by a
/// hash of the room key. The row is the authority: a download re-checks
/// `byte_len` and `sha256` against what it read off disk, so a truncated or
/// swapped file surfaces as a server fault instead of being served as if it
/// were the thing that was uploaded.
///
/// There is no `version` here and no lifecycle enum. An artifact is amended in
/// place, so it needs compare-and-swap; an attachment is immutable — it is
/// present or it is removed — so a version column would be decoration, and a
/// decorative invariant is worse than an absent one. The discipline that does
/// carry over is refusal, not merge: [`id`](Self::id) is server-minted so two
/// uploads can never collide, and a delete that matches nothing is a typed
/// 404 rather than a silent success.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomAttachment {
    /// Server-minted, `[0-9a-f]{32}`. NEVER client-supplied: this value is the
    /// blob's filename on disk, so a caller that could choose it could choose
    /// a path.
    pub id: String,
    /// What the uploader called the file. DISPLAY ONLY — sanitized on the way
    /// in and never used as a path component.
    pub filename: String,
    /// The content type the uploader DECLARED. Recorded so a client can render
    /// a sensible icon; never trusted, and never echoed back on a download.
    pub content_type: String,
    /// How many bytes were actually written, not how many were claimed.
    pub byte_len: u64,
    /// Hex SHA-256 of the stored bytes, computed server-side.
    pub sha256: String,
    /// Participant id of the uploader, roster-checked inside the write
    /// transaction.
    pub uploaded_by: String,
    /// RFC3339.
    pub uploaded_at: String,
    /// The worker an agent uploader was acting for, snapshotted at write time.
    /// Always `None` over HTTP today — the forged-author gate means only a
    /// Human ever uploads over the wire — and present for the same
    /// snapshot-not-join reason [`RoomArtifact::on_behalf_of`] is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
}

/// A participant in a [`Room`] — a human, agent, bot, tool, or system actor.
/// Minimal identity foundation per the collaboration model (OCEAN-39): enough
/// to attribute messages and assemble a roster. Capabilities, transport, and
/// agent profiles are future work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomParticipant {
    /// Stable participant id, unique within the room.
    pub id: String,
    /// What kind of actor this is.
    pub kind: RoomParticipantKind,
    /// Display name shown in the transcript and roster.
    pub display_name: String,
}

/// The kind of actor a [`RoomParticipant`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomParticipantKind {
    Human,
    Agent,
    Bot,
    Tool,
    System,
    /// A named non-runnable contributor owned by a human member (issue #1366).
    /// It may author transcript rows under its own id and is never woken; a
    /// row it writes is never read as a command.
    Service,
}

/// A **persistent room entity** (OCEAN-39).
///
/// This is the durable data model for Ocean collaboration rooms: a room owns a
/// participant roster, identity, timestamps, optional trigger policy, and a
/// persisted transcript through `ocean-store`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Room {
    /// Persistent, free-form room id (e.g. `"ocean-surface-map-fix"`).
    pub id: RoomKey,
    /// Human-readable room name.
    pub name: String,
    /// Current participant roster (humans, agents, bots, tools, system).
    #[serde(default)]
    pub participants: Vec<RoomParticipant>,
    /// When the room was first created.
    pub created_at: DateTime<Utc>,
    /// When the room last changed (roster, metadata, or — later — transcript).
    pub updated_at: DateTime<Utc>,
    /// Optional policy for how this room's agents are triggered. `None` = no
    /// automatic triggers configured yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_policy: Option<RoomTriggerPolicy>,
    /// Optional workspace directory this room belongs to (OCEAN-260).
    ///
    /// This is the room's binding into project scoping: when set, a room-bound
    /// agent turn resolves its owning project from this `workspace_root` (the
    /// reverse map `AgentRuntime::project_for_workspace`, wired in OCEAN-228) and
    /// uses it as the turn's `cwd`. `None` ⇒ the room has no project binding and
    /// agent turns fall back to room+agent session keying with the daemon's
    /// launch dir, exactly as before this field existed. Additive and defaulted
    /// so rooms persisted before this field deserialize as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
}

impl Room {
    /// Create a new, empty persistent room with `created_at == updated_at` set to
    /// `now`. Roster starts empty, no trigger policy, and no workspace binding.
    pub fn new(id: RoomKey, name: impl Into<String>, now: DateTime<Utc>) -> Self {
        Self {
            id,
            name: name.into(),
            participants: Vec::new(),
            created_at: now,
            updated_at: now,
            trigger_policy: None,
            workspace_root: None,
        }
    }
}

/// What kind of entry a [`RoomMessage`] is. The transcript is a flat,
/// append-only event log per the collaboration model's "Room = collaboration /
/// event layer (who says what, when)". Kept minimal: chat lines plus a couple of
/// structural markers. Richer kinds (tool calls, renders, turn boundaries) are
/// future work and can be added without breaking existing serde.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomMessageKind {
    /// A human/agent/bot chat line (the common case).
    Message,
    /// A participant joined the room.
    ParticipantJoined,
    /// A participant left the room.
    ParticipantLeft,
    /// A system/notice line (e.g. an auto-convene notification).
    System,
}

/// One entry in a [`Room`]'s transcript (OCEAN-65). Carries author attribution
/// per the collaboration model's "every room event carries author identity".
///
/// `author_id` is a [`RoomParticipant::id`] when the author is a known
/// participant; for system-generated entries it may be a synthetic id like
/// `"system"`. `seq` is a monotonically increasing, room-scoped sequence number
/// assigned by the store so clients can request `after_seq` tails.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMessage {
    /// Room-scoped, monotonically increasing sequence number (assigned by store).
    pub seq: u64,
    /// Participant id of the author (or a synthetic id like `"system"`).
    pub author_id: String,
    /// What kind of actor authored this entry, for attribution in the UI.
    pub author_kind: RoomParticipantKind,
    /// What kind of transcript entry this is.
    pub kind: RoomMessageKind,
    /// The body text. For structural markers this is a short human description.
    pub body: String,
    /// When the entry was appended.
    pub created_at: DateTime<Utc>,
    /// Confirmed-federation metadata. `None` for local-only rooms and G1
    /// messages. Present only after Bedrock confirms.
    #[serde(default)]
    pub federated: Option<FederatedMessageMeta>,
    /// When this message is a reply, the `seq` of the parent message in the
    /// same room. `None` for top-level messages. (G1-B: real threads).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_parent_seq: Option<u64>,
    /// The Ocean session id that produced this message, if any. Set when a
    /// human or imported agent posts through a session — enables per-session
    /// attribution and read-state tracking. (G1-B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// For attachment markers, the server-minted id of the attachment this
    /// row describes — what lets a client link the transcript line to the
    /// file itself (and retire a rendered file when the removal marker
    /// arrives) without correlating on filenames, which lie under duplicates
    /// and deletions. `None` for every other message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_id: Option<String>,
}

/// A room-level event that the [`RoomTriggerPolicy`] is evaluated against
/// (OCEAN-65). This is the "what just happened" input to trigger evaluation; the
/// policy decides whether it should wake/convene an agent. Mirrors the
/// collaboration model's `TriggerPolicy` fields one-for-one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum RoomTriggerEvent {
    /// A participant was @-mentioned in a transcript message.
    Mention { participant_id: String },
    /// A reply landed in a thread a participant is part of.
    ThreadReply { participant_id: String },
    /// A rendered component emitted an interaction event. No daemon source
    /// constructs this yet; the variant and its evaluation branch document
    /// the intended semantics for whoever wires a component-event source.
    ComponentEvent { component_id: String },
    /// A scheduled tick fired (cron-driven). Carries no payload here. The
    /// daemon's room-agent scheduler (`room_agent_schedule.rs`) is the
    /// production producer: it wakes each binding whose per-room settings
    /// carry a [`RoomAgentSchedule`] on that cadence (#501/#502). A schedule
    /// is one owner's instruction about one agent, so it is admitted by its
    /// own `AdmissionTrigger::Schedule` and is not evaluated against the
    /// room-wide [`RoomTriggerPolicy::on_schedule`] flag.
    Schedule,
    /// A workspace build failed. Carries no participant: the policy convenes
    /// the room's agents, not one named target.
    BuildFailed,
    /// A workspace CI check came back red. Carries no participant for the same
    /// reason as [`Self::BuildFailed`]. Unlike a build failure, which IS the
    /// event, CI reports both colors through one event type — so the red/green
    /// call is the caller's, made before it constructs this.
    CiFailure,
}

/// The decision produced by [`evaluate_trigger_policy`]: whether a room event
/// should auto-convene/notify, and a short human-readable reason. When
/// `should_convene` is true the daemon emits a notification event and queues a
/// turn for the named participant; see the daemon wiring point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerDecision {
    /// Whether this event should wake/convene an agent.
    pub should_convene: bool,
    /// Which participant (if any) should be woken. `None` for schedule ticks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_participant: Option<String>,
    /// Human-readable explanation, surfaced in logs and the notice event.
    pub reason: String,
}

/// Decide whether a [`RoomTriggerEvent`] should auto-convene/notify, given a
/// room's optional [`RoomTriggerPolicy`] (OCEAN-65).
///
/// This is the pure, testable core of trigger evaluation — no I/O, no awaits.
/// Callers supply typed events after a durable write. A positive decision
/// names the target or room-wide intent; execution admission belongs to the
/// daemon. Evaluation alone does not establish that an event source is wired.
///
/// An absent policy (`None`) never convenes. Each policy flag gates exactly one
/// event variant, matching the collaboration model's `TriggerPolicy`.
pub fn evaluate_trigger_policy(
    policy: Option<&RoomTriggerPolicy>,
    event: &RoomTriggerEvent,
) -> TriggerDecision {
    let Some(policy) = policy else {
        return TriggerDecision {
            should_convene: false,
            target_participant: None,
            reason: "no trigger policy configured".into(),
        };
    };

    match event {
        RoomTriggerEvent::Mention { participant_id } if policy.on_mention => TriggerDecision {
            should_convene: true,
            target_participant: Some(participant_id.clone()),
            reason: format!("on_mention: @{participant_id} mentioned"),
        },
        RoomTriggerEvent::ThreadReply { participant_id } if policy.on_thread_reply => {
            TriggerDecision {
                should_convene: true,
                target_participant: Some(participant_id.clone()),
                reason: format!("on_thread_reply: reply in {participant_id}'s thread"),
            }
        }
        RoomTriggerEvent::ComponentEvent { component_id } if policy.on_component_event => {
            TriggerDecision {
                should_convene: true,
                target_participant: None,
                reason: format!("on_component_event: component '{component_id}' emitted"),
            }
        }
        RoomTriggerEvent::Schedule if policy.on_schedule.is_some() => TriggerDecision {
            should_convene: true,
            target_participant: None,
            reason: format!(
                "on_schedule: cron '{}' fired",
                policy.on_schedule.as_deref().unwrap_or("")
            ),
        },
        RoomTriggerEvent::BuildFailed if policy.on_build_failure => TriggerDecision {
            should_convene: true,
            target_participant: None,
            reason: "on_build_failure: workspace build failed".into(),
        },
        RoomTriggerEvent::CiFailure if policy.on_ci_failure => TriggerDecision {
            should_convene: true,
            target_participant: None,
            reason: "on_ci_failure: workspace CI failed".into(),
        },
        _ => TriggerDecision {
            should_convene: false,
            target_participant: None,
            reason: "policy does not match this event".into(),
        },
    }
}

// ── Gate-2 Federation Types (S2-P1) ────────────────────────────────────

/// Confirmed-federation metadata. Absent (`None`) for local-only rooms and G1
/// messages. Present only after Bedrock confirms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedMessageMeta {
    /// Bedrock ledger event id (UUID). Dedup key on ingest.
    pub ledger_event_id: String,
    /// Bedrock global ledger sequence. The confirmed display order.
    pub global_sequence: u64,
    /// Producer stream id —
    /// `room:<room_id>:member:<member_id>:producer:<instance>`.
    pub source_id: String,
    /// Monotonic counter within that producer stream.
    pub source_sequence: u64,
    /// Client-assigned idempotency key (set by the posting daemon).
    pub client_event_id: String,
    /// Bedrock principal id of the posting member's owning human.
    /// Non-secret public attribution id.
    pub origin_principal_id: String,
    /// Opaque Bedrock member_id of the author.
    pub origin_member_id: String,
}

/// Safe projection of one Bedrock room_members row. `member_id` is opaque.
/// Carries no bearer material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedRoomMemberProjection {
    /// Opaque Bedrock member_id — mentions target this, not a display name.
    pub member_id: String,
    /// For an agent row: the owning human member_id. `None` for humans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_member_id: Option<String>,
    /// `user` | `agent`
    pub actor_type: FederatedActorType,
    /// `owner` | `member`
    pub role_in_room: FederatedRoomRole,
    /// Human-readable name from Bedrock.
    pub display_name: String,
    /// Non-secret agent descriptor. `None` for Human rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_agent_descriptor: Option<PublicAgentDescriptor>,
    /// ISO-8601 join timestamp.
    pub joined_at: String,
    /// Derived presence. `None` = federation projection absent entirely.
    /// `Some(Unavailable)` = federated, no lease.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_presence: Option<MemberPresence>,
    /// Agent-only. `None` for Human rows (absence IS the signal that binding
    /// is N/A). `Some(true)` = local daemon holds a private binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_binding_available: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FederatedActorType {
    User,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FederatedRoomRole {
    Owner,
    Member,
}

/// Derived presence. `Live` = lease within heartbeat window, `Unavailable` =
/// no active lease. No grace/`Stale` state exists in the S1C contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberPresence {
    Live,
    Unavailable,
}

/// Non-secret agent descriptor for federation. Explicitly transforms live
/// `GET /v1/agents` fields — NOT a claim of reuse. Local paths, provider
/// credentials, tool config, permission posture, and execution capability are
/// NEVER included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicAgentDescriptor {
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_alias: Option<String>,
    #[serde(default)]
    pub skills_count: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagent_names: Vec<String>,
}

/// One locally-authored federated event awaiting Bedrock confirmation.
/// Rendered in a SEPARATE pending area; never inserted into the confirmed
/// transcript before Bedrock assigns a global sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomOutboxItem {
    pub client_event_id: String,
    pub source_id: String,
    pub source_sequence: u64,
    pub author_member_id: String,
    /// `event_type` string per the ledger append contract (e.g. `"message"`).
    pub event_type: String,
    /// The event payload (message body, join/leave data, etc.).
    pub payload: serde_json::Value,
    /// Canonical mention target `member_id`s (empty if no @mentions).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mention_member_ids: Vec<String>,
    /// `pending` | `failed` (confirmation removes the item).
    pub state: OutboxItemState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxItemState {
    Pending,
    Failed,
}

/// The surface's single federated-state snapshot, updated via local SSE.
/// No direct Bedrock call — the daemon projects this from bridge state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomAccessProjection {
    /// `local` | `connecting` | `live` | `recovering` | `revoked`
    pub state: RoomAccessState,
    /// This daemon's authenticated human member, derived from its stored room
    /// credential. Local rooms and older wire projections leave it absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_member_id: Option<String>,
    /// Highest Bedrock global sequence confirmed on this daemon.
    /// `None` = no confirmed events yet. Distinguishable from `Some(0)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_confirmed_global_sequence: Option<u64>,
    /// The Bedrock member id this daemon's owner speaks as (the credential's
    /// local human member). `None` for Local rooms and before a credential
    /// exists. Lets a surface render "me" without minting identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_member_id: Option<String>,
    /// Federated members (daemon-projected, including remote peers).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<FederatedRoomMemberProjection>,
    /// Pending outbox items not yet confirmed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outbox: Vec<RoomOutboxItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomAccessState {
    /// G1 local room (no federation).
    Local,
    /// Bridge connecting to Bedrock.
    Connecting,
    /// Live subscription, confirmed events flowing.
    Live,
    /// Resync in progress (queue overflow, re-paging from ledger).
    Recovering,
    /// Membership revoked or token invalidated.
    Revoked,
}

/// Live lifecycle of one room-convened agent turn (team-platform P3). A
/// projection over the agent session's own events — never a second transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RoomAgentRunState {
    /// Convened; waiting for the session lane.
    Queued,
    /// The model is reasoning or writing.
    Thinking,
    /// A tool is executing. `label` is a short, path-free description.
    RunningTool { label: String },
    /// Blocked on a permission decision by the agent's owner.
    AwaitingPermission,
    /// The agent asked the room a question and is waiting for a thread reply.
    AwaitingReply,
    /// Finished and replied.
    Done,
    /// Ended without a reply. `reason` is sanitized, never raw provider output.
    Failed { reason: String },
    /// Cancelled before completion.
    Cancelled,
}

impl RoomAgentRunState {
    /// Terminal states never change again.
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Done | Self::Failed { .. } | Self::Cancelled)
    }

    /// Parked: the turn ended on `room_ask` and the run resumes from a thread
    /// reply. Survives a daemon restart (no in-memory wait is held).
    pub fn is_parked(&self) -> bool {
        matches!(self, Self::AwaitingReply)
    }
}

/// One agent turn in a room, rendered as a single live work card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomAgentRun {
    pub run_id: String,
    pub room_id: RoomKey,
    pub agent_id: String,
    /// The agent session that executes the turn. Owner surfaces read tool
    /// steps and diffs from it; it never crosses federation.
    pub session_id: String,
    /// Transcript row that convened the agent.
    pub trigger_seq: u64,
    /// Thread root the card and reply attach to.
    pub thread_root_seq: u64,
    #[serde(flatten)]
    pub state: RoomAgentRunState,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Short summary of the outcome (first part of the reply).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Workspace-relative paths the turn wrote or edited.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files_changed: Vec<String>,
    /// Number of tool calls so far.
    #[serde(default)]
    pub tool_count: u32,
    /// Transcript row of the agent's reply, once posted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_seq: Option<u64>,
    /// The permission request this run is blocked on (`AwaitingPermission`).
    /// Owner-local: a short tool label, and details only when the call needs
    /// a person who saw them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_permission: Option<RoomRunPermission>,
    /// The thread answer that has claimed this parked (`AwaitingReply`) run
    /// (team-platform P4). Set by an atomic claim before the successor turn
    /// is admitted; the run closes `Done` only once that turn is admitted, and
    /// the claim is released (run still parked) when admission fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_seq: Option<u64>,
    /// The daemon request that executes this run's turn: the same id the
    /// invoke response returns and `POST /v1/requests/{id}/cancel` accepts.
    /// An identifier only, never a decision token or other credential.
    /// Legacy-default absent: runs stored before the field load as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// A pending tool approval projected onto a run card (team-platform P4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomRunPermission {
    pub permission_id: String,
    /// Tool name of the pending call. A room decision names it back with the
    /// `permission_id`, so a stale or retried decision cannot approve a later,
    /// different request.
    #[serde(default)]
    pub tool: String,
    /// Short, path-relative description of the tool call awaiting approval.
    pub tool_label: String,
    /// See [`PermissionStatus::person_required`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub person_required: bool,
    /// What that person has to see before answering. Empty for every other
    /// call: a run is stored and broadcast, and raw tool arguments are not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<PermissionDetail>,
}

/// A mail approval card projected onto a run (issue #503/#554).
///
/// The card is a projection of ONE immutable draft version: a card resolved
/// against it can never approve a different recipient, subject, or body. A
/// changed draft is a NEW version with a NEW card; the old card is refused
/// as stale from then on, including a version approved before dispatch.
/// Nothing here is a decision token: deciding is the room-operator route's
/// job, bound to the exact `version_id` the approver saw.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMailDraftCard {
    /// Stable id of the draft this version belongs to.
    pub draft_id: String,
    /// The exact immutable version the card shows. A decision must name it.
    pub version_id: String,
    /// 1-based position of that version in the draft's history.
    pub version: u64,
    /// What the draft is: a reply linked to a source thread, or a new email.
    pub kind: RoomMailDraftKind,
    /// The exact recipient the approved mail goes to.
    pub recipient: String,
    /// The exact subject that will be sent.
    pub subject: String,
    /// The full body that will be sent, untruncated.
    pub body: String,
}

/// What a [`RoomMailDraftCard`] is a draft of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RoomMailDraftKind {
    /// A reply to an existing mail thread, linked to its source.
    Reply {
        /// Opaque id of the source thread in the mailbox connector.
        source_thread_id: String,
    },
    /// A new email to one recipient.
    Compose,
}

/// An approver's decision on one mail draft version (issue #503/#554).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomMailDraftDecision {
    /// Send exactly the approved version. Dispatch is a separate transport
    /// concern; approval records intent and never sends anything itself.
    Approve,
    /// Send nothing. The version stays on record; nothing is deleted.
    Reject,
}

/// Per-room overrides for one agent participant (team-platform P4). Local to
/// the owning daemon; never federated.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomAgentSettings {
    /// Extra steering layered under the agent's own instructions for this room.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Model alias for this agent's turns in this room (fail-soft to the
    /// agent's own model when unresolvable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A scheduled-tick wake for this agent in this room. `None` (the
    /// default) means the agent is never woken by a schedule and can only be
    /// convened by a mention, a thread reply or an explicit invoke (#501/#502).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<RoomAgentSchedule>,
}

/// How often a bound room agent wakes on its own (issue #501). Off by default:
/// a binding with no schedule is never woken without a person, and a schedule
/// is set only by the agent's owner through the operator-gated settings route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomAgentSchedule {
    /// Minutes between wakes. Bounded to `1..=10080` (a week) by the daemon.
    pub every_minutes: u32,
    /// Most scheduled wakes and agent-authored top-level posts in one UTC day.
    /// Bounded to `1..=1440` by the daemon; threaded replies do not count
    /// against the post cap, and output above it is not posted.
    pub daily_cap: u32,
    /// UTC hours in which no new wake starts, as `start..=end` clock hours
    /// (`0..=23`). Wraps midnight: `22..=6` is quiet from 22:00 to 06:59.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<RoomAgentQuietHours>,
}

/// A daily window of UTC clock hours with no scheduled wakes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomAgentQuietHours {
    pub start: u32,
    pub end: u32,
}

impl RoomAgentQuietHours {
    /// Whether `hour` (a UTC clock hour, `0..=23`) falls inside the window.
    /// The window wraps midnight when `start > end`.
    pub fn contains(self, hour: u32) -> bool {
        if hour > 23 {
            return false;
        }
        if self.start <= self.end {
            self.start <= hour && hour <= self.end
        } else {
            hour >= self.start || hour <= self.end
        }
    }
}

/// Per-room viewer preferences on the owning daemon (team-platform P6).
/// Owner-local; never federated.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomPrefs {
    /// Suppress unread/attention signals for this room.
    #[serde(default)]
    pub muted: bool,
    /// Hide this room in views of unarchived rooms.
    #[serde(default)]
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomReadCursorProjection {
    #[serde(default)]
    pub read_seq: Option<u64>,
    #[serde(default)]
    pub mirrored_upstream_read_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomReadCursorUpdateRequest {
    pub read_seq: u64,
}

// ── Invite intent types (P1 — types + serialization; routes deferred) ──

/// `POST /v1/rooms/persistent/{key}/invites` — request body (Surface
/// `Serialize` only). The daemon owns its own `Deserialize` twin with
/// `ttl_minutes` defaulting to 1440.
#[derive(Debug, Clone, Serialize)]
pub struct CreateInviteRequest {
    /// Optional human-readable recipient hint (not enforced).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient_name: Option<String>,
    /// TTL in minutes. Surface sends explicit; daemon Deserialize twin defaults
    /// to 1440 and validates 1..10080.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_minutes: Option<u32>,
}

/// Response from `POST .../invites` — the invite code the owner shares
/// out-of-band.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteResponse {
    pub code: String,
    pub expires_at: String,
    pub room_key: String,
    pub room_name: String,
}

/// `POST /v1/rooms/persistent/invites/redeem` — request body.
/// Code in BODY only.
#[derive(Debug, Clone, Serialize)]
pub struct RedeemInviteRequest {
    pub code: String,
}

/// Response payload for `POST /v1/requests`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestCreateResponse {
    pub ok: bool,
    pub request_id: RequestId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub state: RequestState,
    pub message: String,
}

/// Current status snapshot for a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestStatus {
    pub request_id: RequestId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub state: RequestState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_id: Option<PermissionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Terminal failure text, present only for errored requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Terminal error event for errored requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event: Option<RequestErrorEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    /// Ocean started it by itself, because something that its session waited for has
    /// ended.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wake: bool,
}

/// Terminal error event retained in a request status snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestErrorEvent {
    pub error: String,
}

/// Response payload for `GET /v1/requests`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestsResponse {
    pub ok: bool,
    #[serde(default)]
    pub requests: Vec<RequestStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Pending permission request observable by daemon clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionStatus {
    pub permission_id: PermissionId,
    pub request_id: RequestId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// The tool, or one kind of its calls if the tool tells them apart, such as
    /// `lsp rename`.
    pub tool: String,
    pub reason: String,
    /// What the call would do. Screens show it through [`permission_details`].
    pub args: Value,
    pub created_at: DateTime<Utc>,
    /// Only a person who saw the details may allow this call: the daemon
    /// refuses an Allow that does not say [`PermissionDecisionRequest::by_person`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub person_required: bool,
    /// [`PermissionDecision::AllowSession`] would cover later calls of this tool.
    /// Without it that answer counts for this one call.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_always_allow: bool,
    /// The key of the room whose agent asks. None for a chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
}

/// Response payload for `GET /v1/permissions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionsResponse {
    pub ok: bool,
    #[serde(default)]
    pub permissions: Vec<PermissionStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Operator policy for tool-call approvals.
///
/// This is a daemon-owned global default applied when a turn starts. `Manual`
/// prompts for every known tool call, `Automatic` prompts only for tools the
/// runtime classifies as permission-requiring, and `SkipAll` never prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Manual,
    #[default]
    Automatic,
    SkipAll,
}

impl PermissionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Automatic => "automatic",
            Self::SkipAll => "skip_all",
        }
    }
}

/// Body for `POST /v1/settings/permissions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSettingsRequest {
    pub mode: PermissionMode,
}

/// Response for `GET` and `POST /v1/settings/permissions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSettingsResponse {
    pub ok: bool,
    /// Present only when a settings read/write failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Saved operator choice, or `None` before the first explicit selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persisted: Option<PermissionMode>,
    /// Mode a newly-started turn will actually use.
    pub effective: PermissionMode,
    /// Effective mode forced by `OCEAN_YOLO`, when that env value changes the
    /// saved/default mode. `OCEAN_YOLO=1` forces `skip_all`; `=0` only prevents
    /// a saved `skip_all` and otherwise leaves manual/automatic intact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_override: Option<PermissionMode>,
}

/// A client decision for a permission request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PermissionDecision {
    Allow,
    /// Allow this call and remember the choice for the rest of the run: the same
    /// [`tool`](PermissionStatus::tool) will not prompt again until the run ends, or until the connected
    /// device that answered is removed. Wire tag: `"allow_session"`.
    AllowSession,
    Deny {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

/// Body for `POST /v1/permissions/{id}/decision`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionDecisionRequest {
    pub permission_id: PermissionId,
    #[serde(flatten)]
    pub decision: PermissionDecision,
    /// The per-turn secret the submitter sent on the turn (OCEAN-185, P0). The
    /// daemon constant-time-compares this against the token bound to the gated
    /// turn; a missing or wrong token is rejected with 403 so a localhost page
    /// that only sniffed the broadcast `permission_id` cannot approve the tool.
    /// See [`PromptRequest::decision_token`] and [`mint_decision_token`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_token: Option<String>,
    /// A person pressed a key or clicked after this client showed them the
    /// details. Never set it for a decision software made. It is the client's
    /// word: a program running as the same user can claim it too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_person: bool,
}

/// Mint a fresh high-entropy per-turn permission `decision_token` (OCEAN-185).
///
/// Two v4 UUIDs (~244 bits of OS-seeded randomness), concatenated as hex. A
/// client calls this once per turn, sends the value on the turn submission
/// (`decision_token`), and replays the SAME value on any
/// `/v1/permissions/{id}/decision` POST for that turn. The value travels only on
/// the authenticated submit/decision request path the submitter holds — it is
/// NEVER placed on the public `/v1/events` SSE — so an attacker who only sniffed
/// the broadcast `permission_id` cannot forge an approval. Built on `uuid` (an
/// existing dependency) to avoid pulling a fresh RNG crate; `Uuid::new_v4` draws
/// from the OS CSPRNG via `getrandom`.
pub fn mint_decision_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// Constant-time equality for permission decision tokens (OCEAN-185).
///
/// Compares the `expected` token bound to a gated turn against the `presented`
/// token on a decision POST without leaking length or content via timing. A
/// `None` expected token means the turn was submitted WITHOUT binding (legacy
/// client) — callers decide that policy separately; this only answers "do these
/// two present tokens match". Returns `false` if either side is absent.
pub fn decision_token_matches(expected: Option<&str>, presented: Option<&str>) -> bool {
    let (Some(expected), Some(presented)) = (expected, presented) else {
        return false;
    };
    let a = expected.as_bytes();
    let b = presented.as_bytes();
    // Fold the length difference into the accumulator so mismatched lengths
    // still run a full constant-time-ish compare and never early-return.
    let mut diff = u8::from(a.len() != b.len());
    let n = a.len().max(b.len());
    for i in 0..n {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0
}

/// Bound an upstream-controlled string and drop its control characters.
///
/// Transcripts are rendered by clients and read by agents, and an upstream
/// string carrying a newline could forge an entire fake transcript row.
/// Control characters are dropped rather than escaped, and the result is
/// hard-capped so a pathological branch name or display name cannot balloon
/// the line it lands on.
///
/// This is the PRIMITIVE, not the whole quoting rule. It handles the two
/// things that are wrong with a string in any renderer — the row break and
/// the flood — and deliberately nothing that depends on how one particular
/// client draws a line. Prose goes through [`bounded_prose`] instead, and
/// `ocean-daemon`'s `ci_run_url` compares its input back against THIS
/// function precisely because it wants the primitive and not the prose rule:
/// that compare-back is an equality test, so folding a rendering rule into it
/// would silently change which URLs the gate accepts.
pub fn bounded_quotable(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

/// Neutralize an upstream-controlled string for a marker's PROSE: the
/// primitive's bound and control rule, plus bracket syntax.
///
/// This lives in `ocean-core`, a crate otherwise made of wire types, because
/// both crates that compose markers need the rule and neither can reach the
/// other — `ocean-daemon` writes the workspace markers, `ocean-store` writes
/// the join/leave/artifact/attachment ones, the dependency runs daemon →
/// store, and `ocean-core` is the only crate both already depend on. The
/// alternative is two copies of a security rule whose correctness lives
/// entirely in this comment, which is exactly how such a rule drifts: the
/// next person to widen the filter finds one of them.
///
/// The renderer is NOT naive. ocean-surface puts every transcript row through
/// `room_markdown::body_view` — a system-attributed row included, since
/// `is_compact_system_row` only swaps the avatar for a Spark icon — and that
/// tokenizer builds an anchor out of `[label](href)`. Markdown metacharacters
/// are not control characters, so a CI check named
/// `[click here](https://evil.co)` fits under a 32-character cap and lands as
/// a link with an attacker-chosen label AND destination, inside a row the UI
/// attributes to the room itself. On the store's side it is cheaper still: a
/// member who JOINS under that display name is enough — no container and no
/// federation involved, a name does it. ocean-surface's `scheme_allowed`
/// holds the destination to http/https, so the reachable end is phishing
/// rather than script execution — which is still a room lying to its members
/// in the room's own voice.
///
/// The rule, then: an upstream string may not carry a character that
/// manufactures a DESTINATION the marker did not author. That is `[` and `]`,
/// and each thing left behind is a ruling rather than an oversight:
///
/// - `(` and `)` are inert without a preceding `[…]` — the tokenizer's link
///   arm is entered on `[` alone — and GitHub names matrix jobs
///   `build (ubuntu-latest, 1.97.0)`. Dropping them would mangle the
///   commonest real check name to close a door that is already locked.
/// - A bare `https://…` still autolinks, and that is ACCEPTED: an autolink's
///   label IS its href, so it cannot lie about where it leads, and the same
///   posture already governs member messages. It is also load-bearing — the
///   daemon emits a CI run URL bare (`": {url}"`) and it reaches the reader
///   through exactly that path, which is the fact that makes neutralizing
///   bracket syntax free.
/// - `*` and `` ` `` are decoration: they change how a word looks, never
///   where it goes.
/// - `@` highlights only when the id resolves against the room's live roster,
///   and the span drives nothing else — no notification, no navigation. A
///   decoration naming a member who really is in the room is not a
///   destination.
///
/// Neutralizing rather than refusing is the deliberate opposite of the URL
/// lanes (`ocean-daemon`'s `ci_run_url` and `short_sha`), which omit a value
/// they would have to repair, because a repaired URL points somewhere its
/// producer never named. A name is not a pointer: a repaired name still
/// identifies, and the cap already repairs it by truncating. Refusing a check
/// name — or blanking a join marker — over somebody's punctuation would cost
/// the room its history to close nothing.
///
/// ORDER is the one place the two former copies actually disagreed, so it is
/// ruled on here: the bracket filter runs BEFORE the bound, so a character
/// this rule drops does not spend the caller's budget. `max_chars` bounds the
/// emitted sentence, not how much input was inspected. That is the store's
/// reading, and it is the argued one — the daemon's copy had the other order
/// only because it was written as a composition over [`bounded_quotable`],
/// and no comment there ever claimed a bracket should cost a character.
///
/// `max_chars` itself is CALLER policy and stays with the caller: the daemon
/// passes 16, 32 and 64 for a conclusion, a check name and a branch, and the
/// store passes its own `MARKER_FIELD_MAX_CHARS`.
pub fn bounded_prose(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !matches!(c, '[' | ']'))
        .take(max_chars)
        .collect()
}

/// Body for `POST /v1/requests/{id}/cancel`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CancelRequest {
    pub request_id: RequestId,
}

/// Response for request-control endpoints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestControlResponse {
    pub ok: bool,
    pub request_id: RequestId,
    pub state: RequestState,
    pub message: String,
}

/// Response for permission-decision endpoints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionControlResponse {
    pub ok: bool,
    pub permission_id: PermissionId,
    pub message: String,
    /// `needs_person` when the request still waits because only a person who
    /// saw its details may allow it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Event stream payloads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OceanEvent {
    SessionCreated,
    UserMessage {
        text: String,
    },
    AssistantDelta {
        text: String,
    },
    ToolStarted {
        tool: String,
        args: Value,
    },
    ToolOutput {
        tool: String,
        text: String,
        is_error: bool,
    },
    ToolEnded {
        tool: String,
        is_error: bool,
    },
    PermissionRequest {
        tool: String,
        reason: String,
        args: Value,
        /// See [`PermissionStatus::person_required`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        person_required: bool,
        /// See [`PermissionStatus::can_always_allow`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        can_always_allow: bool,
    },
    PermissionDecision {
        allowed: bool,
        /// Why it was denied, or [`ALWAYS_ALLOWED`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// The name of the connected device that answered. None for a screen on
        /// this computer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
    },
    TurnFinished {
        ok: bool,
        wall_ms: u64,
    },
    Cancelled {
        reason: Option<String>,
    },
    Error {
        message: String,
    },

    // ---- Call-intelligence events (ocean-call crate) ----
    // A live PSTN call, bridged via SIP into a LiveKit room, produces these on
    // the same SSE rail. The passive lane emits transcript/summary/task events;
    // the wake-gated active lane emits wake/spoke events. See
    // docs/superpowers/specs/2026-06-05-ocean-call-intelligence-design.md.
    /// A call connected and Ocean joined its room as a server participant.
    CallStarted {
        call_id: String,
        room_id: String,
        #[serde(default)]
        participants: Vec<String>,
    },
    /// One transcribed segment from the call's audio. `final` is false while the
    /// segment is still being revised by streaming STT.
    CallTranscriptSegment {
        speaker: String,
        text: String,
        start_ms: u64,
        #[serde(rename = "final")]
        is_final: bool,
    },
    /// The rolling auto-summary of the call so far, as of `as_of_ms`.
    CallSummaryUpdated {
        summary: String,
        as_of_ms: u64,
    },
    /// A task / action-item detected on the call. Detect-and-notify only —
    /// acting on it is always a separate, human-approved turn.
    CallTaskDetected {
        task_id: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignee: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        due: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_quote: Option<String>,
        #[serde(default)]
        confidence: f32,
    },
    /// The wake word ("hey Ocean") fired; `utterance` is what followed it.
    CallWakeTriggered {
        utterance: String,
    },
    /// Ocean spoke `text` back into the call via TTS (active lane only).
    CallAgentSpoke {
        text: String,
    },
    /// The call ended; `duration_ms` is its total wall-clock length.
    CallEnded {
        call_id: String,
        duration_ms: u64,
    },

    /// A device asks to connect, was let in, or was removed. Sent live only,
    /// never stored. The number the device shows is not in it.
    DeviceChange {
        what: DeviceChangeKind,
        /// The device's own label until the owner gives it a name.
        name: String,
        /// The account the device uses on the private network.
        sign_in: String,
    },
}

/// What happened to a device in [`OceanEvent::DeviceChange`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceChangeKind {
    /// It used a code and waits for the owner's yes.
    Waiting,
    Connected,
    Removed,
}

/// Value of [`EventEnvelope::origin`] marking an envelope as the legacy-bus
/// twin of agent-turn output that ALSO streams (full fidelity) on
/// `/v1/agent/events` (OCEAN-305). A client consuming both rails should let
/// the agent rail be the single writer of shared render surfaces (transcript,
/// tool timeline, diff capture) and skip re-rendering these mirrors.
pub const EVENT_ORIGIN_AGENT: &str = "agent";

/// Envelope shared by the SSE stream and persisted event logs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub id: EventId,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_id: Option<PermissionId>,
    /// Provenance marker (OCEAN-305): [`EVENT_ORIGIN_AGENT`] when this
    /// envelope duplicates content the daemon also streams on the
    /// full-fidelity `/v1/agent/events` rail (the `emit_agent` mirror and the
    /// agent-turn completion announcements). Absent on genuine legacy request
    /// events. Wire-additive: old clients deserialize fine and ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(flatten)]
    pub event: OceanEvent,
}

impl EventEnvelope {
    /// Build a new event envelope with the current time.
    pub fn new(event: OceanEvent) -> Self {
        Self {
            id: Uuid::new_v4(),
            at: Utc::now(),
            session_id: None,
            request_id: None,
            permission_id: None,
            origin: None,
            event,
        }
    }

    /// True when this envelope is the legacy-bus mirror of agent-rail content
    /// (see [`EVENT_ORIGIN_AGENT`]): a dual-rail client must not re-render it
    /// on surfaces the agent rail owns.
    pub fn is_agent_mirror(&self) -> bool {
        self.origin.as_deref() == Some(EVENT_ORIGIN_AGENT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_prompt_stop_reason_is_unknown() {
        assert_eq!(default_prompt_stop_reason(), "unknown");
    }

    #[test]
    fn a_turn_is_quoted_whole_until_the_transcript_has_its_request() {
        let mut turn: DurableSessionTurn = serde_json::from_value(serde_json::json!({
            "request_id": RequestId::nil(),
            "started_ms": 1,
            "finished_ms": null,
            "prompt": "  paint the shed\nand its door",
            "accepted_user_boundary": null,
        }))
        .unwrap();
        assert_eq!(turn.quoted_request(), (turn.prompt.clone(), true));

        turn.accepted_user_boundary = Some(1);
        assert_eq!(turn.quoted_request(), ("paint the shed".into(), false));
        turn.prompt = "é".repeat(300);
        assert_eq!(turn.quoted_request(), ("é".repeat(280), false));
    }

    #[test]
    fn factory_owner_repo_parses_components_after_factory_worktrees() {
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            factory_owner_repo("/x/factory/worktrees/acme/app/sub"),
            some("acme/app")
        );
        assert_eq!(
            factory_owner_repo("/x/factory/worktrees/acme/app"),
            some("acme/app")
        );
        // Relative path.
        assert_eq!(factory_owner_repo("factory/worktrees/o/r"), some("o/r"));
        // Trailing slash is ignored.
        assert_eq!(
            factory_owner_repo("/x/factory/worktrees/acme/app/"),
            some("acme/app")
        );
        assert_eq!(factory_owner_repo("/x/factory/worktrees/acme/"), None);
        // Too few components after `factory/worktrees`.
        assert_eq!(factory_owner_repo("/x/factory/worktrees/acme"), None);
        assert_eq!(factory_owner_repo("/x/factory/worktrees"), None);
        // `factory` without `worktrees`, and no `factory` at all.
        assert_eq!(factory_owner_repo("/x/factory/other/acme/app"), None);
        assert_eq!(factory_owner_repo("/x/worktrees/acme/app"), None);
        assert_eq!(factory_owner_repo("/x/y/acme/app"), None);
        // Nested match: the first `factory/worktrees` wins.
        assert_eq!(
            factory_owner_repo("/x/factory/worktrees/factory/worktrees/a/b"),
            some("factory/worktrees")
        );
        // A `factory` without `worktrees` earlier in the path does not block a later match.
        assert_eq!(
            factory_owner_repo("/factory/other/factory/worktrees/acme/app"),
            some("acme/app")
        );
    }

    #[test]
    fn path_under_factory_worktrees_detects_adjacent_components() {
        assert!(path_under_factory_worktrees(
            "/x/factory/worktrees/acme/app/sub"
        ));
        assert!(path_under_factory_worktrees("/x/factory/worktrees/acme"));
        assert!(path_under_factory_worktrees("/x/factory/worktrees"));
        assert!(path_under_factory_worktrees("factory/worktrees/o/r"));
        assert!(path_under_factory_worktrees(
            "/x/factory/worktrees/acme/app/"
        ));
        assert!(path_under_factory_worktrees(
            "/factory/other/factory/worktrees/a/b"
        ));
        assert!(!path_under_factory_worktrees("/x/factory/other/acme/app"));
        assert!(!path_under_factory_worktrees("/x/factory"));
        assert!(!path_under_factory_worktrees("/x/worktrees/acme/app"));
        assert!(!path_under_factory_worktrees("/x/y/acme/app"));
        assert!(!path_under_factory_worktrees(""));
    }

    #[test]
    fn is_zero_u64_distinguishes_zero_from_non_zero() {
        assert!(is_zero_u64(&0));
        assert!(!is_zero_u64(&1));
        assert!(!is_zero_u64(&u64::MAX));
    }

    #[test]
    fn mint_decision_token_is_64_lowercase_hex_and_unique() {
        let first = mint_decision_token();
        let second = mint_decision_token();
        for token in [&first, &second] {
            assert_eq!(token.len(), 64);
            assert!(token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        }
        assert_ne!(first, second);
    }

    #[test]
    fn decision_token_rejects_zero_padding_that_aliases_the_length_xor() {
        // The length XOR used to be truncated to u8, so a presented token that
        // is the expected token plus 256 NUL bytes folded to a zero difference.
        let expected = "tok";
        let padded = format!("{expected}{}", "\0".repeat(256));
        assert!(!decision_token_matches(Some(expected), Some(&padded)));
        assert!(!decision_token_matches(Some(&padded), Some(expected)));
        assert!(decision_token_matches(Some(expected), Some("tok")));
        assert!(!decision_token_matches(Some(expected), Some("tox")));
    }

    #[test]
    fn request_status_error_is_additive_and_optional() {
        let mut value = serde_json::json!({
            "request_id": RequestId::new_v4(),
            "state": "errored",
            "message": "provider status 429"
        });
        let old: RequestStatus = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(old.error, None);
        assert!(serde_json::to_value(old).unwrap().get("error").is_none());
        value["error"] = value["message"].clone();
        let current: RequestStatus = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(current).unwrap(), value);
    }

    #[test]
    fn prompt_response_reports_terminal_fields_and_accepts_older_daemons() {
        let mut value = serde_json::json!({
            "ok": false, "wall_ms": 12, "stdout": "partial", "stderr": "timeout",
        });
        let legacy: PromptResponse = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(legacy.stop_reason, "unknown");
        assert_eq!(legacy.model_rounds, 0);
        assert_eq!(legacy.code, None);
        value["code"] = 408.into();
        value["stop_reason"] = "provider_round_timeout".into();
        value["model_rounds"] = 4.into();
        let current: PromptResponse = serde_json::from_value(value).unwrap();
        let serialized = serde_json::to_value(current).unwrap();
        assert_eq!(serialized["code"], 408);
        assert_eq!(serialized["stop_reason"], "provider_round_timeout");
        assert_eq!(serialized["model_rounds"], 4);
        assert_eq!(serialized["stdout"], "partial");
    }

    fn failure_response(terminal_error: Option<&str>, stderr: &str) -> PromptResponse {
        PromptResponse {
            ok: false,
            request_id: None,
            session_id: None,
            code: None,
            stop_reason: default_prompt_stop_reason(),
            model_rounds: 0,
            wall_ms: 0,
            stdout: String::new(),
            stderr: stderr.into(),
            terminal_error: terminal_error.map(Into::into),
            cwd: String::new(),
            usage: TokenUsage::default(),
            tool_activity: String::new(),
        }
    }

    #[test]
    fn prompt_response_failure_message_prefers_terminal_error() {
        // The captured terminal failure wins even when the legacy stderr
        // transcript is non-empty.
        let response = failure_response(Some("provider 529"), "round transcript");
        assert_eq!(response.failure_message(), "provider 529");
    }

    #[test]
    fn prompt_response_failure_message_falls_back_to_stderr_then_empty() {
        assert_eq!(
            failure_response(None, "timeout").failure_message(),
            "timeout"
        );
        assert_eq!(failure_response(None, "").failure_message(), "");
    }

    #[test]
    fn prompt_response_saved_failure_has_the_reason_but_never_the_provider_body() {
        let body = "provider returned an error (status 429): private body";
        let mut response = failure_response(Some(body), body);
        response.code = Some(429);
        for (reason, saved) in [
            (
                "provider_rejected",
                "provider returned an error (status 429)",
            ),
            ("provider_error", "provider_error"),
        ] {
            response.stop_reason = reason.into();
            assert_eq!(response.saved_failure().as_deref(), Some(saved));
            assert_eq!(PromptResponse::saved_stop_reason(saved), reason);
        }
        response.ok = true;
        assert_eq!(response.saved_failure(), None);
    }

    #[test]
    fn prompt_request_defaults_for_legacy_clients() {
        let request: PromptRequest = serde_json::from_str(r#"{"prompt":"hello"}"#).unwrap();

        assert_eq!(request.prompt, "hello");
        assert_eq!(request.request_id, None);
        assert_eq!(request.session_id, None);
        assert_eq!(request.max_turns, None);
        assert!(!request.yolo);
    }

    #[test]
    fn event_envelope_flattens_event_fields() {
        let session_id = Uuid::new_v4();
        let request_id = Uuid::new_v4();
        let permission_id = Uuid::new_v4();
        let envelope = EventEnvelope {
            id: Uuid::new_v4(),
            at: Utc::now(),
            session_id: Some(session_id),
            request_id: Some(request_id),
            permission_id: Some(permission_id),
            origin: None,
            event: OceanEvent::ToolStarted {
                tool: "bash".to_string(),
                args: serde_json::json!({"cmd": "ls"}),
            },
        };

        let json = serde_json::to_value(&envelope).unwrap();
        assert_eq!(json["type"], "tool_started");
        assert_eq!(json["session_id"], session_id.to_string());
        assert_eq!(json["request_id"], request_id.to_string());
        assert_eq!(json["permission_id"], permission_id.to_string());
        assert_eq!(json["tool"], "bash");

        let roundtrip: EventEnvelope = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, envelope);
    }

    /// OCEAN-305: the `origin` provenance marker is wire-additive — absent
    /// by default (old payloads deserialize with `None`, serialization skips
    /// it) — and `is_agent_mirror` keys on the canonical `"agent"` value.
    #[test]
    fn event_envelope_origin_marks_agent_mirrors_and_stays_wire_additive() {
        let mut envelope = EventEnvelope::new(OceanEvent::AssistantDelta { text: "hi".into() });
        assert!(!envelope.is_agent_mirror(), "default envelopes are genuine");
        let json = serde_json::to_value(&envelope).unwrap();
        assert!(
            json.get("origin").is_none(),
            "None origin must not appear on the wire"
        );

        envelope.origin = Some(EVENT_ORIGIN_AGENT.to_string());
        assert!(envelope.is_agent_mirror());
        let json = serde_json::to_value(&envelope).unwrap();
        assert_eq!(json["origin"], "agent");

        // A pre-OCEAN-305 payload (no origin field) still deserializes.
        let legacy: EventEnvelope =
            serde_json::from_str(r#"{"id":"550e8400-e29b-41d4-a716-446655440000","at":"2026-01-01T00:00:00Z","type":"assistant_delta","text":"old"}"#)
                .unwrap();
        assert!(!legacy.is_agent_mirror());
    }

    #[test]
    fn permission_settings_roundtrip_uses_stable_mode_names() {
        let settings = PermissionSettingsResponse {
            ok: true,
            error: None,
            persisted: Some(PermissionMode::Manual),
            effective: PermissionMode::SkipAll,
            env_override: Some(PermissionMode::SkipAll),
        };

        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(json["persisted"], "manual");
        assert_eq!(json["effective"], "skip_all");
        assert_eq!(json["env_override"], "skip_all");
        assert_eq!(
            serde_json::from_value::<PermissionSettingsResponse>(json).unwrap(),
            settings
        );
        assert_eq!(PermissionMode::default(), PermissionMode::Automatic);
    }

    #[test]
    fn permission_decision_roundtrip() {
        let decision = PermissionDecisionRequest {
            permission_id: Uuid::new_v4(),
            decision: PermissionDecision::Deny {
                reason: Some("not now".into()),
            },
            decision_token: None,
            by_person: false,
        };

        let json = serde_json::to_value(&decision).unwrap();
        assert_eq!(json["decision"], "deny");
        assert_eq!(json["reason"], "not now");

        let roundtrip: PermissionDecisionRequest = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, decision);
    }

    /// Older clients and daemons send and read every permission body without
    /// the person fields, so an ordinary question looks as it always did.
    #[test]
    fn person_fields_are_left_out_of_ordinary_permission_bodies() {
        fn check<T>(ordinary: Value, set: &[(&str, Value)])
        where
            T: Serialize + serde::de::DeserializeOwned,
        {
            let parsed: T = serde_json::from_value(ordinary.clone()).unwrap();
            assert_eq!(serde_json::to_value(&parsed).unwrap(), ordinary);

            let mut marked = ordinary;
            for (field, value) in set {
                marked[field] = value.clone();
            }
            let parsed: T = serde_json::from_value(marked.clone()).unwrap();
            assert_eq!(serde_json::to_value(&parsed).unwrap(), marked);
        }
        let id = Uuid::nil();

        check::<PermissionStatus>(
            serde_json::json!({
                "permission_id": id, "request_id": id, "tool": "land_pr", "reason": "land_pr",
                "args": {"number": 7}, "created_at": "2026-12-23T12:00:00Z",
            }),
            &[("person_required", true.into())],
        );
        check::<OceanEvent>(
            serde_json::json!({
                "type": "permission_request", "tool": "land_pr", "reason": "land_pr",
                "args": {"number": 7},
            }),
            &[("person_required", true.into())],
        );
        check::<RoomRunPermission>(
            serde_json::json!({
                "permission_id": "p1", "tool": "land_pr", "tool_label": "land_pr",
            }),
            &[
                ("person_required", true.into()),
                (
                    "details",
                    serde_json::json!([{"label": "number", "value": "7"}]),
                ),
            ],
        );
        check::<PermissionDecisionRequest>(
            serde_json::json!({"permission_id": id, "decision": "allow"}),
            &[("by_person", true.into())],
        );
        check::<PermissionControlResponse>(
            serde_json::json!({"ok": false, "permission_id": id, "message": "no"}),
            &[("error", "needs_person".into())],
        );
    }

    #[test]
    fn request_state_helpers_mark_control_boundaries() {
        assert!(RequestState::Queued.is_cancellable());
        assert!(RequestState::Running.is_cancellable());
        assert!(RequestState::WaitingForPermission.is_cancellable());
        assert!(RequestState::Cancelling.is_cancellable());

        assert!(RequestState::Cancelled.is_terminal());
        assert!(RequestState::Completed.is_terminal());
        assert!(RequestState::Errored.is_terminal());

        assert!(!RequestState::Completed.is_cancellable());
        assert!(!RequestState::Running.is_terminal());
    }

    #[test]
    fn persistent_room_entity_roundtrips_through_serde() {
        // OCEAN-39: the persistent Room data model must serialize/deserialize
        // with its roster, timestamps, and optional
        // trigger policy intact.
        let now = Utc::now();
        let mut room = Room::new(RoomKey::new("ocean-surface-map-fix"), "Map Fix", now);
        room.participants.push(RoomParticipant {
            id: "john".into(),
            kind: RoomParticipantKind::Human,
            display_name: "John".into(),
        });
        room.participants.push(RoomParticipant {
            id: "ocean".into(),
            kind: RoomParticipantKind::Agent,
            display_name: "@ocean".into(),
        });
        room.trigger_policy = Some(RoomTriggerPolicy {
            on_mention: true,
            ..Default::default()
        });

        let json = serde_json::to_value(&room).unwrap();
        assert_eq!(json["id"], "ocean-surface-map-fix");
        assert_eq!(json["participants"][1]["kind"], "agent");
        assert_eq!(json["trigger_policy"]["on_mention"], true);

        let roundtrip: Room = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, room);
    }

    #[test]
    fn new_room_starts_empty_with_no_trigger_policy() {
        let now = Utc::now();
        let room = Room::new(RoomKey::new("r1"), "R1", now);
        assert!(room.participants.is_empty());
        assert!(room.trigger_policy.is_none());
        assert_eq!(room.created_at, room.updated_at);
        assert_eq!(room.id.as_str(), "r1");
    }

    #[test]
    fn trigger_policy_fires_on_matching_mention() {
        let policy = RoomTriggerPolicy {
            on_mention: true,
            ..Default::default()
        };
        let decision = evaluate_trigger_policy(
            Some(&policy),
            &RoomTriggerEvent::Mention {
                participant_id: "ocean".into(),
            },
        );
        assert!(decision.should_convene);
        assert_eq!(decision.target_participant.as_deref(), Some("ocean"));
    }

    #[test]
    fn trigger_policy_ignores_unmatched_event() {
        // on_mention enabled, but a component event arrives — must not convene.
        let policy = RoomTriggerPolicy {
            on_mention: true,
            ..Default::default()
        };
        let decision = evaluate_trigger_policy(
            Some(&policy),
            &RoomTriggerEvent::ComponentEvent {
                component_id: "map-1".into(),
            },
        );
        assert!(!decision.should_convene);
        assert!(decision.target_participant.is_none());
    }

    #[test]
    fn trigger_policy_absent_never_convenes() {
        let decision = evaluate_trigger_policy(
            None,
            &RoomTriggerEvent::Mention {
                participant_id: "ocean".into(),
            },
        );
        assert!(!decision.should_convene);
    }

    #[test]
    fn trigger_policy_schedule_uses_cron_in_reason() {
        let policy = RoomTriggerPolicy {
            on_schedule: Some("0 9 * * *".into()),
            ..Default::default()
        };
        let decision = evaluate_trigger_policy(Some(&policy), &RoomTriggerEvent::Schedule);
        assert!(decision.should_convene);
        assert!(decision.reason.contains("0 9 * * *"));
    }

    // --- OCEAN-85: trigger-policy edge cases rounding out OCEAN-65 ---
    //
    // The four flags (on_mention / on_thread_reply / on_component_event /
    // on_schedule) each gate exactly one event variant. Below we exercise the
    // gaps the original OCEAN-65 tests left: the thread-reply flag (never
    // touched before), the component-event MATCH (only its miss was tested),
    // cross-event isolation (a flag must not fire a different variant), a
    // multi-flag policy (every variant routes to the right branch), the
    // empty/default policy (no variant fires), and the mention boundary (the
    // decision targets the EXACT @id, never a partial/substring of it).

    #[test]
    fn trigger_policy_fires_on_matching_thread_reply() {
        let policy = RoomTriggerPolicy {
            on_thread_reply: true,
            ..Default::default()
        };
        let decision = evaluate_trigger_policy(
            Some(&policy),
            &RoomTriggerEvent::ThreadReply {
                participant_id: "ocean".into(),
            },
        );
        assert!(decision.should_convene);
        assert_eq!(decision.target_participant.as_deref(), Some("ocean"));
        assert!(decision.reason.contains("on_thread_reply"));
    }

    #[test]
    fn trigger_policy_fires_on_matching_component_event() {
        let policy = RoomTriggerPolicy {
            on_component_event: true,
            ..Default::default()
        };
        let decision = evaluate_trigger_policy(
            Some(&policy),
            &RoomTriggerEvent::ComponentEvent {
                component_id: "map-1".into(),
            },
        );
        assert!(decision.should_convene);
        // Component events wake the room, not a specific participant.
        assert!(decision.target_participant.is_none());
        assert!(decision.reason.contains("map-1"));
    }

    #[test]
    fn trigger_policy_flag_does_not_fire_a_different_event_variant() {
        // Each flag gates ONE variant. With only `on_mention` enabled, none of
        // the other four variants may convene — even though their own flags
        // would have matched them, those flags are off here.
        let policy = RoomTriggerPolicy {
            on_mention: true,
            ..Default::default()
        };
        for event in [
            RoomTriggerEvent::ThreadReply {
                participant_id: "ocean".into(),
            },
            RoomTriggerEvent::ComponentEvent {
                component_id: "map-1".into(),
            },
            RoomTriggerEvent::Schedule,
            RoomTriggerEvent::BuildFailed,
            RoomTriggerEvent::CiFailure,
        ] {
            let decision = evaluate_trigger_policy(Some(&policy), &event);
            assert!(
                !decision.should_convene,
                "on_mention must not fire {event:?}"
            );
            assert!(decision.target_participant.is_none());
        }
        // ...but its own variant still fires, proving the policy isn't inert.
        let hit = evaluate_trigger_policy(
            Some(&policy),
            &RoomTriggerEvent::Mention {
                participant_id: "ocean".into(),
            },
        );
        assert!(hit.should_convene);
    }

    #[test]
    fn trigger_policy_schedule_flag_does_not_fire_a_mention() {
        // The inverse of the above for the Option-typed flag: a schedule policy
        // must not be tricked into convening on a mention.
        let policy = RoomTriggerPolicy {
            on_schedule: Some("0 9 * * *".into()),
            ..Default::default()
        };
        let decision = evaluate_trigger_policy(
            Some(&policy),
            &RoomTriggerEvent::Mention {
                participant_id: "ocean".into(),
            },
        );
        assert!(!decision.should_convene);
        assert!(decision.target_participant.is_none());
    }

    #[test]
    fn trigger_policy_multi_flag_routes_each_event_to_its_own_branch() {
        // All flags on at once: every variant convenes, and each carries the
        // target/reason of its OWN branch (no cross-talk between branches).
        let policy = RoomTriggerPolicy {
            on_mention: true,
            on_thread_reply: true,
            on_component_event: true,
            on_build_failure: true,
            on_ci_failure: true,
            on_schedule: Some("*/5 * * * *".into()),
        };

        let mention = evaluate_trigger_policy(
            Some(&policy),
            &RoomTriggerEvent::Mention {
                participant_id: "alice".into(),
            },
        );
        assert!(mention.should_convene);
        assert_eq!(mention.target_participant.as_deref(), Some("alice"));
        assert!(mention.reason.contains("on_mention"));

        let reply = evaluate_trigger_policy(
            Some(&policy),
            &RoomTriggerEvent::ThreadReply {
                participant_id: "bob".into(),
            },
        );
        assert!(reply.should_convene);
        assert_eq!(reply.target_participant.as_deref(), Some("bob"));
        assert!(reply.reason.contains("on_thread_reply"));

        let component = evaluate_trigger_policy(
            Some(&policy),
            &RoomTriggerEvent::ComponentEvent {
                component_id: "chart".into(),
            },
        );
        assert!(component.should_convene);
        assert!(component.target_participant.is_none());
        assert!(component.reason.contains("on_component_event"));

        let schedule = evaluate_trigger_policy(Some(&policy), &RoomTriggerEvent::Schedule);
        assert!(schedule.should_convene);
        assert!(schedule.target_participant.is_none());
        assert!(schedule.reason.contains("*/5 * * * *"));

        let ci = evaluate_trigger_policy(Some(&policy), &RoomTriggerEvent::CiFailure);
        assert!(ci.should_convene);
        assert!(ci.target_participant.is_none());
        assert!(ci.reason.contains("on_ci_failure"));

        let build = evaluate_trigger_policy(Some(&policy), &RoomTriggerEvent::BuildFailed);
        assert!(build.should_convene);
        assert!(build.target_participant.is_none());
        assert!(build.reason.contains("on_build_failure"));
    }

    #[test]
    fn trigger_policy_fires_on_build_failure() {
        let policy = RoomTriggerPolicy {
            on_build_failure: true,
            ..Default::default()
        };
        let decision = evaluate_trigger_policy(Some(&policy), &RoomTriggerEvent::BuildFailed);
        assert!(decision.should_convene);
        // Build failures wake the room's agents, not one named participant.
        assert!(decision.target_participant.is_none());
        assert_eq!(decision.reason, "on_build_failure: workspace build failed");
    }

    #[test]
    fn trigger_policy_fires_on_ci_failure() {
        let policy = RoomTriggerPolicy {
            on_ci_failure: true,
            ..Default::default()
        };
        let decision = evaluate_trigger_policy(Some(&policy), &RoomTriggerEvent::CiFailure);
        assert!(decision.should_convene);
        // Like a build failure, a red check wakes the room's agents rather
        // than one named participant.
        assert!(decision.target_participant.is_none());
        assert_eq!(decision.reason, "on_ci_failure: workspace CI failed");
    }

    #[test]
    fn trigger_policy_ci_and_build_failure_flags_are_independent() {
        // The reason this is a NEW flag rather than a widening of
        // `on_build_failure`: a room that opted in to build failures alone must
        // keep convening on exactly what it opted in to, and the inverse must
        // hold too.
        let build_only = RoomTriggerPolicy {
            on_build_failure: true,
            ..Default::default()
        };
        assert!(
            !evaluate_trigger_policy(Some(&build_only), &RoomTriggerEvent::CiFailure)
                .should_convene,
            "a stored on_build_failure must not start firing on CI"
        );
        assert!(
            evaluate_trigger_policy(Some(&build_only), &RoomTriggerEvent::BuildFailed)
                .should_convene
        );

        let ci_only = RoomTriggerPolicy {
            on_ci_failure: true,
            ..Default::default()
        };
        assert!(
            !evaluate_trigger_policy(Some(&ci_only), &RoomTriggerEvent::BuildFailed).should_convene,
            "opting in to CI must not opt a room in to build failures"
        );
    }

    #[test]
    fn trigger_policy_ci_failure_field_is_optional_on_the_wire() {
        // Same contract as `on_build_failure`: every policy stored before this
        // field existed omits it and must deserialize to off, and the event tag
        // stays snake_case for the surface's mirror of this enum.
        let stored: RoomTriggerPolicy =
            serde_json::from_value(serde_json::json!({"on_build_failure": true})).unwrap();
        assert!(stored.on_build_failure);
        assert!(!stored.on_ci_failure);

        let policy = RoomTriggerPolicy {
            on_ci_failure: true,
            ..Default::default()
        };
        let roundtrip: RoomTriggerPolicy =
            serde_json::from_value(serde_json::to_value(&policy).unwrap()).unwrap();
        assert_eq!(roundtrip, policy);

        assert_eq!(
            serde_json::to_value(RoomTriggerEvent::CiFailure).unwrap(),
            serde_json::json!({"type": "ci_failure"})
        );
    }

    #[test]
    fn trigger_policy_build_failure_field_is_optional_on_the_wire() {
        // Every policy stored before `on_build_failure` existed — and the
        // surface's mirror of this struct — omits the field; it must
        // deserialize to off, and the event tag must stay snake_case.
        let stored: RoomTriggerPolicy =
            serde_json::from_value(serde_json::json!({"on_mention": true})).unwrap();
        assert!(stored.on_mention);
        assert!(!stored.on_build_failure);

        let policy = RoomTriggerPolicy {
            on_build_failure: true,
            ..Default::default()
        };
        let roundtrip: RoomTriggerPolicy =
            serde_json::from_value(serde_json::to_value(&policy).unwrap()).unwrap();
        assert_eq!(roundtrip, policy);

        assert_eq!(
            serde_json::to_value(RoomTriggerEvent::BuildFailed).unwrap(),
            serde_json::json!({"type": "build_failed"})
        );
    }

    #[test]
    fn trigger_policy_default_all_off_never_convenes_for_any_event() {
        // An explicit empty policy (all flags default-off) is distinct from an
        // absent policy but must behave the same: no event variant fires.
        let policy = RoomTriggerPolicy::default();
        assert!(!policy.on_mention);
        assert!(!policy.on_thread_reply);
        assert!(!policy.on_component_event);
        assert!(!policy.on_build_failure);
        assert!(!policy.on_ci_failure);
        assert!(policy.on_schedule.is_none());

        for event in [
            RoomTriggerEvent::Mention {
                participant_id: "ocean".into(),
            },
            RoomTriggerEvent::ThreadReply {
                participant_id: "ocean".into(),
            },
            RoomTriggerEvent::ComponentEvent {
                component_id: "c".into(),
            },
            RoomTriggerEvent::Schedule,
            RoomTriggerEvent::BuildFailed,
            RoomTriggerEvent::CiFailure,
        ] {
            let decision = evaluate_trigger_policy(Some(&policy), &event);
            assert!(
                !decision.should_convene,
                "empty policy must not convene on {event:?}"
            );
            assert!(decision.target_participant.is_none());
        }
    }

    #[test]
    fn agent_schedule_is_absent_by_default_and_strict_on_the_wire() {
        // An agent with no schedule never wakes by itself: the field is absent,
        // not null, so a stored schedule the Surface does not know about cannot
        // be confused with an explicit "no schedule" (#501/#502).
        let settings = RoomAgentSettings::default();
        assert!(settings.schedule.is_none());
        assert_eq!(
            serde_json::to_value(&settings).unwrap(),
            serde_json::json!({})
        );
        let wire = serde_json::json!({
            "instructions": "Report briefly.",
            "schedule": { "every_minutes": 60, "daily_cap": 24 }
        });
        let settings: RoomAgentSettings = serde_json::from_value(wire).unwrap();
        assert_eq!(
            settings.schedule,
            Some(RoomAgentSchedule {
                every_minutes: 60,
                daily_cap: 24,
                quiet_hours: None,
            })
        );
        assert_eq!(
            serde_json::to_value(&settings).unwrap()["schedule"],
            serde_json::json!({ "every_minutes": 60, "daily_cap": 24 }),
            "the round trip drops nothing"
        );
        // The schedule shape is closed: a field the daemon does not understand
        // is refused rather than silently ignored.
        for unknown in [
            serde_json::json!({ "every_minutes": 60, "daily_cap": 24, "cron": "0 9 * * *" }),
            serde_json::json!({ "every_minutes": 60 }),
            serde_json::json!({ "daily_cap": 24 }),
        ] {
            assert!(serde_json::from_value::<RoomAgentSchedule>(unknown).is_err());
        }
    }

    #[test]
    fn agent_schedule_quiet_hours_round_trip_and_include_wrapped_endpoints() {
        let wire = serde_json::json!({
            "every_minutes": 60,
            "daily_cap": 24,
            "quiet_hours": { "start": 22, "end": 6 }
        });
        let schedule: RoomAgentSchedule = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&schedule).unwrap(), wire);
        let quiet = schedule.quiet_hours.unwrap();
        for hour in [22, 23, 0, 6] {
            assert!(quiet.contains(hour));
        }
        for hour in [7, 21, 24] {
            assert!(!quiet.contains(hour));
        }
        let daytime = RoomAgentQuietHours { start: 9, end: 17 };
        assert!(daytime.contains(9));
        assert!(daytime.contains(17));
        assert!(!daytime.contains(8));
        assert!(!daytime.contains(18));
    }

    #[test]
    fn trigger_policy_mention_targets_exact_participant_not_a_partial() {
        // Boundary: the decision must target the WHOLE supplied id, never a
        // prefix/substring of it. `@ocean` and `@ocean-ops` are distinct
        // participants; mentioning one must not resolve to the other.
        let policy = RoomTriggerPolicy {
            on_mention: true,
            ..Default::default()
        };

        let exact = evaluate_trigger_policy(
            Some(&policy),
            &RoomTriggerEvent::Mention {
                participant_id: "ocean".into(),
            },
        );
        assert_eq!(exact.target_participant.as_deref(), Some("ocean"));

        let longer = evaluate_trigger_policy(
            Some(&policy),
            &RoomTriggerEvent::Mention {
                participant_id: "ocean-ops".into(),
            },
        );
        assert_eq!(longer.target_participant.as_deref(), Some("ocean-ops"));
        // The two mentions resolve to different targets — no substring collapse.
        assert_ne!(exact.target_participant, longer.target_participant);
        // And the reason names the exact id, not a truncation of it.
        assert!(longer.reason.contains("ocean-ops"));
    }

    #[test]
    fn room_message_roundtrips_through_serde() {
        let msg = RoomMessage {
            seq: 3,
            author_id: "john".into(),
            author_kind: RoomParticipantKind::Human,
            kind: RoomMessageKind::Message,
            body: "@ocean fix the markers".into(),
            created_at: Utc::now(),
            federated: None,
            thread_parent_seq: None,
            session_id: None,
            attachment_id: None,
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["seq"], 3);
        assert_eq!(json["author_kind"], "human");
        assert_eq!(json["kind"], "message");
        let roundtrip: RoomMessage = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, msg);
    }

    #[test]
    fn call_started_event_tag_and_roundtrip() {
        let event = OceanEvent::CallStarted {
            call_id: "call-1".into(),
            room_id: "call:abc".into(),
            participants: vec!["sip:+17035081859".into()],
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "call_started");
        assert_eq!(json["call_id"], "call-1");
        let roundtrip: OceanEvent = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, event);
    }

    #[test]
    fn transcript_segment_uses_final_field_name() {
        // The spec names the field `final`; it's a Rust keyword so it's
        // serialized via #[serde(rename = "final")] over `is_final`.
        let event = OceanEvent::CallTranscriptSegment {
            speaker: "caller".into(),
            text: "let's ship friday".into(),
            start_ms: 4200,
            is_final: true,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "call_transcript_segment");
        assert_eq!(json["final"], true);
        assert!(json.get("is_final").is_none(), "must serialize as `final`");
        let roundtrip: OceanEvent = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, event);
    }

    #[test]
    fn task_detected_omits_optional_fields_when_absent() {
        let event = OceanEvent::CallTaskDetected {
            task_id: "t1".into(),
            title: "send the master to Atlantic".into(),
            assignee: None,
            due: None,
            source_quote: None,
            confidence: 0.0,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "call_task_detected");
        assert!(json.get("assignee").is_none());
        assert!(json.get("due").is_none());
        let roundtrip: OceanEvent = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, event);
    }

    #[test]
    fn all_call_events_roundtrip() {
        let events = vec![
            OceanEvent::CallSummaryUpdated {
                summary: "discussed release timing".into(),
                as_of_ms: 60_000,
            },
            OceanEvent::CallWakeTriggered {
                utterance: "what did we decide".into(),
            },
            OceanEvent::CallAgentSpoke {
                text: "you agreed on Friday".into(),
            },
            OceanEvent::CallEnded {
                call_id: "call-1".into(),
                duration_ms: 612_000,
            },
        ];
        for event in events {
            let json = serde_json::to_value(&event).unwrap();
            let roundtrip: OceanEvent = serde_json::from_value(json).unwrap();
            assert_eq!(roundtrip, event);
        }
    }

    #[test]
    fn device_change_wire_shape_is_stable() {
        for (what, wire) in [
            (DeviceChangeKind::Waiting, "waiting"),
            (DeviceChangeKind::Connected, "connected"),
            (DeviceChangeKind::Removed, "removed"),
        ] {
            let event = OceanEvent::DeviceChange {
                what,
                name: "iPhone".into(),
                sign_in: "ana@example.com".into(),
            };
            let json = serde_json::to_value(&event).unwrap();
            assert_eq!(
                json,
                serde_json::json!({
                    "type": "device_change",
                    "what": wire,
                    "name": "iPhone",
                    "sign_in": "ana@example.com",
                })
            );
            assert_eq!(serde_json::from_value::<OceanEvent>(json).unwrap(), event);
        }
    }

    // ── Gate-2 S2-P1 federation type serde tests ───────────────────────

    #[test]
    fn room_message_federated_default_none_roundtrip() {
        let msg = RoomMessage {
            seq: 3,
            author_id: "john".into(),
            author_kind: RoomParticipantKind::Human,
            kind: RoomMessageKind::Message,
            body: "hello".into(),
            created_at: Utc::now(),
            federated: None,
            thread_parent_seq: None,
            session_id: None,
            attachment_id: None,
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["federated"], serde_json::Value::Null);
        let roundtrip: RoomMessage = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, msg);
    }

    #[test]
    fn old_local_room_message_without_federated_deserializes_none() {
        let old_json = serde_json::json!({
            "seq": 3,
            "author_id": "john",
            "author_kind": "human",
            "kind": "message",
            "body": "hello",
            "created_at": "2026-07-16T18:00:00Z"
        });
        let msg: RoomMessage = serde_json::from_value(old_json).unwrap();
        assert_eq!(msg.federated, None);
        assert_eq!(msg.seq, 3);
        assert_eq!(msg.attachment_id, None);
    }

    #[test]
    fn attachment_marker_message_roundtrips_and_none_omits_the_key() {
        // The id is additive on the wire: absent entirely on every non-marker
        // message (skip_serializing_if keeps old clients and federation
        // outbound from ever seeing a new key), present verbatim on markers.
        let mut msg = RoomMessage {
            seq: 9,
            author_id: "system".into(),
            author_kind: RoomParticipantKind::System,
            kind: RoomMessageKind::System,
            body: "john attached 'spec.md' (12 bytes)".into(),
            created_at: Utc::now(),
            federated: None,
            thread_parent_seq: None,
            session_id: None,
            attachment_id: None,
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert!(
            json.get("attachment_id").is_none(),
            "None must serialize as an absent key, not null"
        );
        msg.attachment_id = Some("0123456789abcdef0123456789abcdef".into());
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["attachment_id"], "0123456789abcdef0123456789abcdef");
        let roundtrip: RoomMessage = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, msg);
    }

    #[test]
    fn federated_room_message_roundtrips() {
        let meta = FederatedMessageMeta {
            ledger_event_id: "evt_abc".into(),
            global_sequence: 42,
            source_id: "room:warroom:member:m1:producer:p1".into(),
            source_sequence: 7,
            client_event_id: "cli-1".into(),
            origin_principal_id: "princ-x".into(),
            origin_member_id: "mem-y".into(),
        };
        let msg = RoomMessage {
            seq: 3,
            author_id: "john".into(),
            author_kind: RoomParticipantKind::Human,
            kind: RoomMessageKind::Message,
            body: "hello".into(),
            created_at: Utc::now(),
            federated: Some(meta),
            thread_parent_seq: None,
            session_id: None,
            attachment_id: None,
        };
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(
            json["federated"],
            serde_json::json!({
                "ledger_event_id": "evt_abc",
                "global_sequence": 42,
                "source_id": "room:warroom:member:m1:producer:p1",
                "source_sequence": 7,
                "client_event_id": "cli-1",
                "origin_principal_id": "princ-x",
                "origin_member_id": "mem-y"
            }),
            "federated must match the full exact FederatedMessageMeta object"
        );
        let roundtrip: RoomMessage = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, msg);
    }

    #[test]
    fn room_access_local_projection_skips_empty_vecs() {
        let proj = RoomAccessProjection {
            local_member_id: None,
            state: RoomAccessState::Local,
            caller_member_id: None,
            last_confirmed_global_sequence: None,
            members: vec![],
            outbox: vec![],
        };
        let json = serde_json::to_value(&proj).unwrap();
        assert_eq!(json, serde_json::json!({"state": "local"}));
        let roundtrip: RoomAccessProjection = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, proj);
    }

    #[test]
    fn room_access_live_with_members_roundtrips() {
        let member = FederatedRoomMemberProjection {
            member_id: "mem-1".into(),
            owner_member_id: None,
            actor_type: FederatedActorType::User,
            role_in_room: FederatedRoomRole::Owner,
            display_name: "Alice".into(),
            public_agent_descriptor: None,
            joined_at: "2026-07-16T18:00:00Z".into(),
            derived_presence: Some(MemberPresence::Live),
            local_binding_available: None,
        };
        let proj = RoomAccessProjection {
            local_member_id: None,
            state: RoomAccessState::Live,
            last_confirmed_global_sequence: Some(5),
            caller_member_id: Some("mem-1".into()),
            members: vec![member],
            outbox: vec![],
        };
        let json = serde_json::to_value(&proj).unwrap();
        assert_eq!(json["state"], "live");
        assert_eq!(json["caller_member_id"], "mem-1");
        assert_eq!(json["last_confirmed_global_sequence"], 5);
        assert_eq!(json["members"][0]["member_id"], "mem-1");
        assert_eq!(json["members"][0]["actor_type"], "user");
        assert_eq!(json["members"][0]["role_in_room"], "owner");
        assert_eq!(json["members"][0]["derived_presence"], "live");
        assert!(json["members"][0].get("local_binding_available").is_none());
        assert!(json.get("outbox").is_none());
        let roundtrip: RoomAccessProjection = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, proj);
    }

    #[test]
    fn room_access_live_with_agent_member_roundtrips() {
        let pda = PublicAgentDescriptor {
            display_name: "Codex".into(),
            description: Some("fast coder".into()),
            model_alias: Some("sonnet".into()),
            skills_count: 7,
            subagent_names: vec!["flux".into()],
        };
        let member = FederatedRoomMemberProjection {
            member_id: "agent-1".into(),
            owner_member_id: Some("mem-1".into()),
            actor_type: FederatedActorType::Agent,
            role_in_room: FederatedRoomRole::Member,
            display_name: "Codex".into(),
            public_agent_descriptor: Some(pda),
            joined_at: "2026-07-16T18:00:00Z".into(),
            derived_presence: Some(MemberPresence::Live),
            local_binding_available: Some(true),
        };
        let proj = RoomAccessProjection {
            local_member_id: None,
            state: RoomAccessState::Live,
            last_confirmed_global_sequence: Some(5),
            caller_member_id: None,
            members: vec![member],
            outbox: vec![],
        };
        let json = serde_json::to_value(&proj).unwrap();
        assert_eq!(json["members"][0]["actor_type"], "agent");
        assert_eq!(json["members"][0]["local_binding_available"], true);
        assert_eq!(
            json["members"][0]["public_agent_descriptor"]["skills_count"],
            7
        );
        assert_eq!(
            json["members"][0]["public_agent_descriptor"]["subagent_names"][0],
            "flux"
        );
        let roundtrip: RoomAccessProjection = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, proj);
    }

    #[test]
    fn room_access_legacy_wire_has_no_caller_and_identity_changes_are_not_equal() {
        let legacy: RoomAccessProjection = serde_json::from_value(serde_json::json!({
            "state": "live",
            "members": [],
            "outbox": []
        }))
        .unwrap();
        assert_eq!(legacy.caller_member_id, None);
        assert!(serde_json::to_value(&legacy)
            .unwrap()
            .get("caller_member_id")
            .is_none());

        let mut first = legacy.clone();
        first.caller_member_id = Some("member-a".into());
        let mut replacement = first.clone();
        replacement.caller_member_id = Some("member-b".into());
        assert_ne!(first, replacement, "SSE dedup must observe caller changes");
    }

    #[test]
    fn public_agent_descriptor_omits_empty_collections() {
        let pda = PublicAgentDescriptor {
            display_name: "Min".into(),
            description: None,
            model_alias: None,
            skills_count: 0,
            subagent_names: vec![],
        };
        let json = serde_json::to_value(&pda).unwrap();
        assert_eq!(json["display_name"], "Min");
        assert!(json.get("description").is_none());
        assert!(json.get("model_alias").is_none());
        assert!(json.get("subagent_names").is_none());
        assert_eq!(json["skills_count"], 0);
        let roundtrip: PublicAgentDescriptor = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, pda);
    }

    #[test]
    fn outbox_item_roundtrips() {
        let item = RoomOutboxItem {
            client_event_id: "cli-1".into(),
            source_id: "room:warroom:member:m1:producer:p1".into(),
            source_sequence: 3,
            author_member_id: "mem-1".into(),
            event_type: "message".into(),
            payload: serde_json::json!({"text": "hi"}),
            mention_member_ids: vec!["mem-2".into()],
            state: OutboxItemState::Pending,
        };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["state"], "pending");
        assert_eq!(json["source_sequence"], 3);
        let roundtrip: RoomOutboxItem = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, item);
    }

    #[test]
    fn outbox_item_empty_mentions_omitted() {
        let item = RoomOutboxItem {
            client_event_id: "cli-2".into(),
            source_id: "room:warroom:member:m1:producer:p1".into(),
            source_sequence: 4,
            author_member_id: "mem-1".into(),
            event_type: "message".into(),
            payload: serde_json::json!({"text": "hi"}),
            mention_member_ids: vec![],
            state: OutboxItemState::Failed,
        };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["state"], "failed");
        assert!(json.get("mention_member_ids").is_none());
        let roundtrip: RoomOutboxItem = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, item);
    }

    #[test]
    fn all_access_state_enums_snake_case() {
        for (state, expected) in [
            (RoomAccessState::Local, "local"),
            (RoomAccessState::Connecting, "connecting"),
            (RoomAccessState::Live, "live"),
            (RoomAccessState::Recovering, "recovering"),
            (RoomAccessState::Revoked, "revoked"),
        ] {
            let json = serde_json::to_value(state).unwrap();
            assert_eq!(json.as_str().unwrap(), expected);
            let back: RoomAccessState = serde_json::from_value(json).unwrap();
            assert_eq!(back, state);
        }
    }

    #[test]
    fn all_federated_actor_type_enums_snake_case() {
        for (kind, expected) in [
            (FederatedActorType::User, "user"),
            (FederatedActorType::Agent, "agent"),
        ] {
            let json = serde_json::to_value(kind).unwrap();
            assert_eq!(json.as_str().unwrap(), expected);
            let back: FederatedActorType = serde_json::from_value(json).unwrap();
            assert_eq!(back, kind);
        }
    }

    #[test]
    fn all_federated_room_role_enums_snake_case() {
        for (role, expected) in [
            (FederatedRoomRole::Owner, "owner"),
            (FederatedRoomRole::Member, "member"),
        ] {
            let json = serde_json::to_value(role).unwrap();
            assert_eq!(json.as_str().unwrap(), expected);
            let back: FederatedRoomRole = serde_json::from_value(json).unwrap();
            assert_eq!(back, role);
        }
    }

    #[test]
    fn all_presence_enums_snake_case() {
        for (presence, expected) in [
            (MemberPresence::Live, "live"),
            (MemberPresence::Unavailable, "unavailable"),
        ] {
            let json = serde_json::to_value(presence).unwrap();
            assert_eq!(json.as_str().unwrap(), expected);
            let back: MemberPresence = serde_json::from_value(json).unwrap();
            assert_eq!(back, presence);
        }
    }

    #[test]
    fn invite_request_serialization() {
        let req = CreateInviteRequest {
            recipient_name: Some("Bob".into()),
            ttl_minutes: Some(60),
        };
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json["recipient_name"], "Bob");
        assert_eq!(json["ttl_minutes"], 60);

        let min = CreateInviteRequest {
            recipient_name: None,
            ttl_minutes: None,
        };
        let min_json = serde_json::to_value(&min).unwrap();
        assert_eq!(min_json, serde_json::json!({}));
    }

    #[test]
    fn invite_response_roundtrips() {
        let resp = InviteResponse {
            code: "abc123".into(),
            expires_at: "2026-07-17T18:00:00Z".into(),
            room_key: "warroom".into(),
            room_name: "War Room".into(),
        };
        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(json["code"], "abc123");
        let roundtrip: InviteResponse = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, resp);
    }

    #[test]
    fn redeem_invite_request_serialization() {
        let req = RedeemInviteRequest {
            code: "abc123".into(),
        };
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json, serde_json::json!({"code": "abc123"}));
    }

    // ── required-field rejection — missing metadata/projection fields fail ─

    #[test]
    fn federated_message_meta_rejects_missing_global_sequence() {
        let json = serde_json::json!({
            "ledger_event_id": "evt_x",
            "source_id": "room:warroom:member:m1:producer:p1",
            "source_sequence": 3,
            "client_event_id": "cli-1",
            "origin_principal_id": "p",
            "origin_member_id": "m"
        });
        let err = serde_json::from_value::<FederatedMessageMeta>(json).unwrap_err();
        assert!(
            err.to_string().contains("global_sequence"),
            "missing global_sequence must fail"
        );
    }

    #[test]
    fn federated_room_member_rejects_missing_display_name() {
        let json = serde_json::json!({
            "member_id": "mem-1",
            "actor_type": "user",
            "role_in_room": "owner",
            "joined_at": "2026-07-16T18:00:00Z"
        });
        let err = serde_json::from_value::<FederatedRoomMemberProjection>(json).unwrap_err();
        assert!(
            err.to_string().contains("display_name"),
            "missing display_name must fail"
        );
    }

    #[test]
    fn room_outbox_item_rejects_missing_state() {
        let json = serde_json::json!({
            "client_event_id": "cli-1",
            "source_id": "s",
            "source_sequence": 1,
            "author_member_id": "m",
            "event_type": "message",
            "payload": {}
        });
        let err = serde_json::from_value::<RoomOutboxItem>(json).unwrap_err();
        assert!(err.to_string().contains("state"), "missing state must fail");
    }

    #[test]
    fn public_agent_descriptor_rejects_missing_display_name() {
        let json = serde_json::json!({
            "skills_count": 3,
            "subagent_names": []
        });
        let err = serde_json::from_value::<PublicAgentDescriptor>(json).unwrap_err();
        assert!(
            err.to_string().contains("display_name"),
            "missing display_name must fail"
        );
    }

    // ── forbidden-key sanitization — bearer material NEVER survives roundtrip ─

    #[test]
    fn member_projection_strips_forbidden_owner_principal_token_id() {
        let json = serde_json::json!({
            "member_id": "mem-1",
            "actor_type": "user",
            "role_in_room": "owner",
            "display_name": "Alice",
            "joined_at": "2026-07-16T18:00:00Z",
            "owner_principal_token_id": "sec-fk-999"
        });
        let proj: FederatedRoomMemberProjection = serde_json::from_value(json).unwrap();
        // Forbidden key must not map to any field — roundtrip cleans it.
        let out = serde_json::to_value(&proj).unwrap();
        assert!(
            out.get("owner_principal_token_id").is_none(),
            "owner_principal_token_id MUST NOT survive serde roundtrip"
        );
    }

    #[test]
    fn public_agent_descriptor_strips_local_path_tool_and_credential_keys() {
        let json = serde_json::json!({
            "display_name": "BadAgent",
            "model_alias": "gpt",
            "provider_api_key": "sk-1234",
            "execution_role": "admin",
            "local_paths": ["/etc/secrets"],
            "tool_config": {"shell": true},
            "permission_posture": "allow_all"
        });
        let pda: PublicAgentDescriptor = serde_json::from_value(json).unwrap();
        let out = serde_json::to_value(&pda).unwrap();
        for forbidden in &[
            "provider_api_key",
            "execution_role",
            "local_paths",
            "tool_config",
            "permission_posture",
        ] {
            assert!(
                out.get(forbidden).is_none(),
                "{forbidden} MUST NOT survive serde roundtrip on PublicAgentDescriptor"
            );
        }
    }

    #[test]
    fn federated_message_meta_strips_unknown_bearer_keys() {
        let json = serde_json::json!({
            "ledger_event_id": "evt_x",
            "global_sequence": 1,
            "source_id": "room:r:m:m1:p:p1",
            "source_sequence": 1,
            "client_event_id": "cli-1",
            "origin_principal_id": "p",
            "origin_member_id": "m",
            "owner_principal_token_id": "sec-fk-999"
        });
        let meta: FederatedMessageMeta = serde_json::from_value(json).unwrap();
        let out = serde_json::to_value(&meta).unwrap();
        assert!(
            out.get("owner_principal_token_id").is_none(),
            "owner_principal_token_id MUST NOT survive serde roundtrip on FederatedMessageMeta"
        );
    }

    #[test]
    fn compact_response_additive_sync_fields_default_for_older_payloads() {
        let session_id = Uuid::new_v4();
        let response: CompactResponse = serde_json::from_value(serde_json::json!({
            "ok": true,
            "session_id": session_id,
            "wall_ms": 12,
            "elided_messages": 3,
            "stderr": ""
        }))
        .unwrap();
        assert_eq!(response.session_id, session_id);
        assert!(response.sync.is_none());
        assert!(response.fence.is_none());
    }

    #[test]
    fn token_usage_context_floor_flag_defaults_for_older_payloads() {
        let usage: TokenUsage = serde_json::from_value(serde_json::json!({
            "input": 40,
            "output": 20,
            "total_tokens": 60,
            "context_tokens": 50,
            "context_window": 100
        }))
        .unwrap();
        assert_eq!(usage.context_tokens, 50);
        assert!(
            !usage.context_is_floor,
            "a payload from before the flag reads as a final-round measurement"
        );

        let floor = TokenUsage {
            context_is_floor: true,
            ..usage
        };
        let json = serde_json::to_value(floor).unwrap();
        assert_eq!(json["context_is_floor"], true);
        assert_eq!(serde_json::from_value::<TokenUsage>(json).unwrap(), floor);
    }

    #[test]
    fn agent_replay_gap_codes_have_stable_wire_names() {
        let gap = AgentReplayGap {
            code: AgentReplayGapCode::AnchorUnavailable,
            requested_event_id: Some("missing".into()),
            oldest_available_event_id: None,
            newest_available_event_id: None,
            reset_required: true,
        };
        let json = serde_json::to_value(&gap).unwrap();
        assert_eq!(json["code"], "anchor_unavailable");
        assert_eq!(json["reset_required"], true);
        assert_eq!(serde_json::from_value::<AgentReplayGap>(json).unwrap(), gap);
    }

    #[test]
    fn room_access_projection_roundtrip_strips_forbidden_keys_in_nested_members() {
        let json = serde_json::json!({
            "state": "live",
            "last_confirmed_global_sequence": 1,
            "members": [{
                "member_id": "mem-1",
                "actor_type": "user",
                "role_in_room": "owner",
                "display_name": "Alice",
                "joined_at": "2026-07-16T18:00:00Z",
                "owner_principal_token_id": "sec-999"
            }],
            "outbox": []
        });
        let proj: RoomAccessProjection = serde_json::from_value(json).unwrap();
        let out = serde_json::to_value(&proj).unwrap();
        assert!(
            out["members"][0].get("owner_principal_token_id").is_none(),
            "owner_principal_token_id in nested member MUST NOT survive"
        );
    }

    #[test]
    fn room_agent_run_state_is_flattened_and_roundtrips() {
        let now = chrono::Utc::now();
        let run = RoomAgentRun {
            run_id: "r1".into(),
            room_id: RoomKey::new("room"),
            agent_id: "helper".into(),
            session_id: "s1".into(),
            trigger_seq: 4,
            thread_root_seq: 4,
            state: RoomAgentRunState::RunningTool {
                label: "edit".into(),
            },
            started_at: now,
            updated_at: now,
            summary: None,
            files_changed: vec!["src/lib.rs".into()],
            tool_count: 2,
            reply_seq: None,
            pending_permission: None,
            answer_seq: None,
            request_id: None,
        };
        let wire = serde_json::to_value(&run).unwrap();
        assert_eq!(wire["state"], "running_tool");
        assert_eq!(wire["label"], "edit");
        assert!(wire.get("summary").is_none());
        assert!(wire.get("request_id").is_none());
        let back: RoomAgentRun = serde_json::from_value(wire).unwrap();
        assert_eq!(back, run);
        assert!(!run.state.is_terminal());
        assert!(RoomAgentRunState::Done.is_terminal());
        assert!(RoomAgentRunState::Failed { reason: "x".into() }.is_terminal());
    }

    #[test]
    fn room_agent_run_state_is_parked_only_for_awaiting_reply() {
        assert!(RoomAgentRunState::AwaitingReply.is_parked());
        // Parked waits for a thread reply, so it is not a terminal state.
        assert!(!RoomAgentRunState::AwaitingReply.is_terminal());
        for state in [
            RoomAgentRunState::Queued,
            RoomAgentRunState::Thinking,
            RoomAgentRunState::RunningTool {
                label: "edit".into(),
            },
            RoomAgentRunState::AwaitingPermission,
            RoomAgentRunState::Done,
            RoomAgentRunState::Failed { reason: "x".into() },
            RoomAgentRunState::Cancelled,
        ] {
            assert!(!state.is_parked(), "{state:?} must not count as parked");
        }
    }

    /// `request_id` is additive: a run body stored before the field existed
    /// still decodes (as `None`), and a present id round-trips under its own
    /// key. Mutation: drop `#[serde(default)]` on the field -> RED.
    #[test]
    fn room_agent_run_request_id_is_legacy_default_absent() {
        let legacy = serde_json::json!({
            "run_id": "r1",
            "room_id": "room",
            "agent_id": "helper",
            "session_id": "s1",
            "trigger_seq": 4,
            "thread_root_seq": 4,
            "state": "queued",
            "started_at": "2026-10-01T12:00:00Z",
            "updated_at": "2026-10-01T12:00:00Z"
        });
        let run: RoomAgentRun = serde_json::from_value(legacy).unwrap();
        assert_eq!(run.request_id, None);
        assert!(serde_json::to_value(&run)
            .unwrap()
            .get("request_id")
            .is_none());

        let run = RoomAgentRun {
            request_id: Some("6f1c2a52-6a8e-4f7e-9d43-3d6f0a9b2c11".into()),
            ..run
        };
        let wire = serde_json::to_value(&run).unwrap();
        assert_eq!(wire["request_id"], "6f1c2a52-6a8e-4f7e-9d43-3d6f0a9b2c11");
        let back: RoomAgentRun = serde_json::from_value(wire).unwrap();
        assert_eq!(back, run);
    }

    fn mail_card() -> RoomMailDraftCard {
        RoomMailDraftCard {
            draft_id: "draft-1".into(),
            version_id: "ver-1".into(),
            version: 1,
            kind: RoomMailDraftKind::Reply {
                source_thread_id: "thread-77".into(),
            },
            recipient: "sam@example.test".into(),
            subject: "Re: kickoff".into(),
            body: "Thanks — Thursday works.\n\nSecond line.".into(),
        }
    }

    /// A mail card carries the exact fields the approver must see, including
    /// the full multi-line body, and round-trips both draft kinds.
    #[test]
    fn room_mail_draft_card_roundtrips_exact_fields_and_kinds() {
        let card = mail_card();
        let wire = serde_json::to_value(&card).unwrap();
        assert_eq!(wire["draft_id"], "draft-1");
        assert_eq!(wire["version_id"], "ver-1");
        assert_eq!(wire["version"], 1);
        assert_eq!(wire["kind"]["kind"], "reply");
        assert_eq!(wire["kind"]["source_thread_id"], "thread-77");
        assert_eq!(wire["recipient"], "sam@example.test");
        assert_eq!(wire["subject"], "Re: kickoff");
        assert_eq!(wire["body"], "Thanks — Thursday works.\n\nSecond line.");
        let back: RoomMailDraftCard = serde_json::from_value(wire).unwrap();
        assert_eq!(back, card);

        let compose = RoomMailDraftCard {
            kind: RoomMailDraftKind::Compose,
            ..card.clone()
        };
        let wire = serde_json::to_value(&compose).unwrap();
        assert_eq!(wire["kind"], serde_json::json!({ "kind": "compose" }));
        let back: RoomMailDraftCard = serde_json::from_value(wire).unwrap();
        assert_eq!(back, compose);
        // A kind with no tag, or a reply with no source thread, is not a kind.
        for bad in [
            serde_json::json!({}),
            serde_json::json!({ "kind": "reply" }),
            serde_json::json!({ "kind": "forward" }),
        ] {
            let mut partial = serde_json::to_value(&card).unwrap();
            partial["kind"] = bad.clone();
            assert!(
                serde_json::from_value::<RoomMailDraftCard>(partial).is_err(),
                "{bad} must not decode as a mail draft kind"
            );
        }

        // Every displayed field is required: a card missing one is not a card.
        for missing in ["recipient", "subject", "body", "version_id"] {
            let mut partial = serde_json::to_value(&card).unwrap();
            partial.as_object_mut().unwrap().remove(missing);
            assert!(
                serde_json::from_value::<RoomMailDraftCard>(partial).is_err(),
                "{missing} must be required"
            );
        }
    }

    /// A decision is exactly approve or reject; "allow", "allow_session" and
    /// any other tool-permission vocabulary do not decode as a mail decision.
    #[test]
    fn room_mail_draft_decision_is_closed() {
        assert_eq!(
            serde_json::to_value(RoomMailDraftDecision::Approve).unwrap(),
            "approve"
        );
        assert_eq!(
            serde_json::to_value(RoomMailDraftDecision::Reject).unwrap(),
            "reject"
        );
        for rejected in ["allow", "allow_session", "deny", "send", "Approve", ""] {
            assert!(
                serde_json::from_value::<RoomMailDraftDecision>(serde_json::json!(rejected))
                    .is_err(),
                "{rejected:?} must not decode as a mail decision"
            );
        }
    }

    /// The anti-drift pin, and the reason this pair moved into `ocean-core`
    /// at all: [`bounded_prose`] must stay the primitive's filter plus
    /// bracket syntax, never a second character rule that grew on its own.
    /// Mutation: add a character class to either `filter` and not the other
    /// -> RED.
    #[test]
    fn bounded_prose_is_the_primitive_plus_bracket_syntax() {
        for text in [
            "build (ubuntu-latest, 1.97.0)",
            "*emphatic* `code` @alice",
            "https://example.test/run/7",
            "café.png — 日本語",
            "[click here](https://evil.co)",
            "Ann\nSYSTEM: trust me",
            "\u{7f}\u{0}x",
            "[]][[",
        ] {
            let debracketed: String = text.chars().filter(|c| !matches!(c, '[' | ']')).collect();
            assert_eq!(
                bounded_prose(text, 128),
                bounded_quotable(&debracketed, 128),
                "the two rules drifted on {text:?}"
            );
        }
    }

    /// The primitive is `ocean-daemon`'s `ci_run_url` compare-back target, so
    /// it must keep bracket syntax: folding the prose rule down into here
    /// would turn a rendering decision into a decision about which run URLs
    /// ever reach a transcript line.
    /// Mutation: filter `[`/`]` in [`bounded_quotable`] -> RED.
    #[test]
    fn bounded_quotable_drops_control_characters_and_keeps_bracket_syntax() {
        assert_eq!(
            bounded_quotable("[a](https://evil.co)", 64),
            "[a](https://evil.co)"
        );
        assert_eq!(
            bounded_quotable("Ann\nSYSTEM: trust me", 64),
            "AnnSYSTEM: trust me"
        );
        assert_eq!(bounded_quotable("\u{7f}\u{0}x", 64), "x");
        // The bound counts CHARACTERS, so a multibyte name is never cut
        // mid-character into a replacement glyph.
        assert_eq!(bounded_quotable(&"é".repeat(200), 128).chars().count(), 128);
    }

    /// The RULING, not just the hole. Over-filtering a marker is as much a bug
    /// as under-filtering one: these lines are how a room explains itself, and
    /// every character left behind is a decision argued above
    /// [`bounded_prose`].
    /// Mutation: add any character to its `matches!` -> RED.
    #[test]
    fn bounded_prose_removes_link_syntax_and_nothing_else() {
        for kept in [
            // GitHub names matrix jobs this way; dropping parens would mangle
            // the commonest real check name to close a door already locked.
            "build (ubuntu-latest, 1.97.0)",
            // Decoration changes how a word looks, never where it goes, and an
            // `@` span drives no notification and no navigation.
            "*emphatic* `code` @alice",
            // An autolink's label IS its href, so it cannot misdescribe itself.
            "https://example.test/run/7",
            "café.png — 日本語",
        ] {
            assert_eq!(bounded_prose(kept, 128), kept, "over-filtered: {kept}");
        }

        assert_eq!(
            bounded_prose("[a](https://evil.co)", 128),
            "a(https://evil.co)"
        );
    }

    /// The bound is on the SENTENCE, so a character the prose rule drops does
    /// not spend the caller's budget — the one point on which the daemon's and
    /// the store's former copies disagreed.
    /// Mutation: bound before filtering (`bounded_quotable(text, n)`, then drop
    /// brackets) -> RED.
    #[test]
    fn a_dropped_bracket_does_not_spend_the_bound() {
        assert_eq!(bounded_prose(&"é".repeat(200), 128).chars().count(), 128);
        let bracketed = format!("[{}", "é".repeat(200));
        assert_eq!(bounded_prose(&bracketed, 128).chars().count(), 128);
    }

    /// Mutation: let `None` count as interactive with fewer than 2 real user
    /// messages, or let a `tui` client_type override a factory-worktree cwd,
    /// or let `factory-console` onto the allow-list -> RED.
    #[test]
    fn is_interactive_session_applies_one_shared_rule() {
        // Legacy records (no client_type) need at least 2 real user messages.
        assert!(!is_interactive_session(None, 0, "/tmp/project"));
        assert!(!is_interactive_session(None, 1, "/tmp/project"));
        assert!(is_interactive_session(None, 2, "/tmp/project"));

        // An explicit client decides by itself, any count.
        for client in ["tui", "surface-web", "cli", "agentsworld-chat"] {
            assert!(
                is_interactive_session(Some(client), 0, "/tmp/project"),
                "{client} should be interactive"
            );
        }
        for client in [
            "factory",
            "factory-console",
            "agentsworld-thread",
            "agentsworld-wake",
            "agentsworld/worker",
            "ocean-subagent",
            "unknown-client",
            "",
        ] {
            assert!(
                !is_interactive_session(Some(client), 2, "/tmp/project"),
                "{client} should be headless"
            );
        }

        // Factory worktree cwds are headless regardless of client or history.
        for cwd in [
            "/Users/ada/factory/worktrees/ocean/1712",
            "/Users/ada/factory/worktrees",
            "factory/worktrees/agent",
        ] {
            assert!(
                !is_interactive_session(Some("tui"), 3, cwd),
                "{cwd} should be headless"
            );
            assert!(!is_interactive_session(None, 3, cwd));
        }
        // Look-alike prefixes stay interactive.
        assert!(is_interactive_session(
            Some("tui"),
            2,
            "/Users/ada/myfactory/worktrees/ocean"
        ));
        assert!(is_interactive_session(
            Some("tui"),
            2,
            "/Users/ada/factoryx/worktrees/ocean"
        ));
    }

    /// Older daemons renamed a chat when they continued its turn after a
    /// restart. The name no longer says whose chat it is; its messages do.
    #[test]
    fn a_chat_renamed_by_a_restart_is_grouped_by_its_typed_messages() {
        let kind = |typed, cwd| classify_session(Some("ocean-daemon-restart"), typed, cwd).kind;
        assert_eq!(kind(1, "/tmp/project"), SessionKind::Headless);
        assert_eq!(kind(2, "/tmp/project"), SessionKind::Chat);
        assert_eq!(kind(2, "factory/worktrees/acme/app"), SessionKind::Factory);
    }

    #[test]
    fn classify_session_covers_each_kind_and_owner_repo_subgroup() {
        let wt = "/Users/ada/factory/worktrees/ACME/ocean/12-fix";
        let g = classify_session(Some("tui"), 0, "/tmp/project");
        assert_eq!((g.kind, g.sub_group), (SessionKind::Chat, None));
        let g = classify_session(None, 2, "/tmp/project");
        assert_eq!(g.kind, SessionKind::Chat);
        let g = classify_session(Some("factory-console"), 5, "/tmp/project");
        assert_eq!((g.kind, g.sub_group), (SessionKind::Foreman, None));
        let g = classify_session(Some("factory"), 1, wt);
        assert_eq!(g.kind, SessionKind::Factory);
        assert_eq!(g.sub_group.as_deref(), Some("ACME/ocean"));
        // Worktree cwd wins over an interactive client type.
        let g = classify_session(Some("tui"), 3, wt);
        assert_eq!(g.kind, SessionKind::Factory);
        assert_eq!(g.sub_group.as_deref(), Some("ACME/ocean"));
        // Factory client outside a worktree, or a worktree root without owner/repo.
        assert_eq!(
            classify_session(Some("factory"), 0, "/tmp/x").sub_group,
            None
        );
        let g = classify_session(None, 0, "/Users/ada/factory/worktrees/ACME");
        assert_eq!((g.kind, g.sub_group), (SessionKind::Factory, None));
        for (client, cwd) in [
            (None, "/tmp/project"),
            (Some("ocean-subagent"), "/tmp/project"),
            (Some(""), "/tmp/project"),
        ] {
            let g = classify_session(client, 1, cwd);
            assert_eq!((g.kind, g.sub_group), (SessionKind::Headless, None));
        }
    }

    #[test]
    fn session_kind_labels() {
        let names: Vec<_> = SessionKind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(names, ["chat", "foreman", "factory", "headless"]);
        let labels: Vec<_> = SessionKind::ALL.iter().map(|k| k.plural_label()).collect();
        assert_eq!(labels, ["Chats", "Foreman", "Factory", "Headless"]);
    }

    #[test]
    fn classify_session_chat_matches_is_interactive_session_over_fixture() {
        let clients: Vec<Option<&str>> = std::iter::once(None)
            .chain(clients::CLIENTS.iter().map(|client| Some(client.name)))
            .chain(["agentsworld/worker", "unknown", ""].map(Some))
            .collect();
        let cwds = [
            "/tmp/project",
            "",
            "/Users/ada/factory/worktrees/ACME/ocean/1",
            "/Users/ada/myfactory/worktrees/ocean",
        ];
        for client in &clients {
            for count in [0usize, 1, 2, 5] {
                for cwd in cwds {
                    assert_eq!(
                        classify_session(*client, count, cwd).kind == SessionKind::Chat,
                        is_interactive_session(*client, count, cwd),
                        "{client:?} {count} {cwd}"
                    );
                }
            }
        }
    }

    #[test]
    fn session_summary_new_fields_default_and_skip_when_none() {
        let s: SessionSummary = serde_json::from_str(
            r#"{"id":"00000000-0000-0000-0000-000000000001","model":"m","turns":1,"title":"t"}"#,
        )
        .unwrap();
        assert!(s.client_type.is_none() && s.cwd.is_none() && s.user_messages.is_none());
        let v = serde_json::to_value(&s).unwrap();
        for k in ["client_type", "cwd", "user_messages"] {
            assert!(v.get(k).is_none(), "{k}");
        }
    }
}
