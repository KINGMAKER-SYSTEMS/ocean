//! Ocean Agent SDK — first-class coding-agent primitives for the Ocean runtime.
//!
//! This crate defines the typed product vocabulary shared by the Ocean daemon and
//! all Ocean clients (TUI, CLI, future SDK consumers).  It is intentionally
//! separate from `ocean-core` so the product contract is explicit and isolated.
//!
//! # Design principles
//!
//! - **Session-scoped turns**: every agent action belongs to an `AgentSession` and
//!   an `AgentTurn`.  A session accumulates context across turns.
//!
//! - **Foreground only, explicit tools**: tool calls run immediately and are
//!   streamed to the client.  No background autonomy in V0.
//!
//! - **Typed event stream**: `AgentTurnEvent` is the canonical SSE payload type.
//!   Clients deserialize each `data:` line as JSON.
//!
//! - **SQLite for durability**: sessions, turns, and event logs are the primary
//!   store.  JSONL export is available for debugging but is not authoritative.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// Per-turn reasoning effort. Re-exported from `ocean-protocol` so clients can
/// set `AgentTurnRequest::thinking_level` without depending on the protocol
/// crate directly.
pub use ocean_protocol::ThinkingLevel;

/// Start of a saved user row that is a note from the runtime to the model.
/// Re-exported from `ocean-protocol` for clients that read raw saved rows.
pub use ocean_protocol::RUNTIME_NOTE_PREFIX;

/// [`ContextUsage::source`] for a reading taken at a completed turn's final
/// round.
pub const CONTEXT_SOURCE_FINAL_ROUND: &str = "provider_reported_final_round";
/// [`ContextUsage::source`] for a reading taken before a failure or a
/// turn-limit stop. Tool results saved after that request are not in it.
pub const CONTEXT_SOURCE_LAST_COMPLETED_ROUND: &str = "provider_reported_last_completed_round";

/// Truthful context-window occupancy measured at one provider request boundary.
/// `used_tokens` is the provider-reported total token consumption for one
/// request, not cumulative turn usage or a local estimate. For a completed
/// turn it is the final round. For a failed, cancelled or timed-out turn, or
/// one stopped at its turn limit, it is the last round that completed, so tool
/// results saved after that request are not in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsage {
    pub used_tokens: u64,
    pub context_window: u64,
    /// Stable provenance label: [`CONTEXT_SOURCE_FINAL_ROUND`], or
    /// [`CONTEXT_SOURCE_LAST_COMPLETED_ROUND`] when the reading was taken
    /// before a failure (a failed turn, or a stop-hook continuation that failed
    /// after an otherwise successful turn) or before a turn-limit stop.
    pub source: String,
    /// Daemon wall-clock timestamp (Unix milliseconds) when the turn's provider
    /// measurement was published.
    pub measured_at_ms: i64,
}

impl ContextUsage {
    /// True when the reading was taken before a failure or a turn-limit stop,
    /// so the saved transcript can be larger than `used_tokens`.
    pub fn is_floor(&self) -> bool {
        self.source == CONTEXT_SOURCE_LAST_COMPLETED_ROUND
    }
}

/// Ocean Buddy watch/iPhone/backend card and event vocabulary.
pub mod buddy;

pub mod live_output;
/// What turns changed in a project, and how to take it back.
pub mod undo;

/// Strict authority and wire contracts for shared sessions (OMP MP01).
pub mod shared_session;

/// Strict metadata-only lifecycle/service protocol DTOs for native extensions.
pub mod extension_lifecycle;

/// Private, session-bound execution kernel wire contract (OMP EX01).
pub mod execution_kernel;

/// Surface patch protocol — the shared agent-native canvas mutation contract.
/// See [`surface`] for the wire types.
pub mod surface;

/// Surface convergent-merge layer — the CRDT-lite that lets the operator and an
/// agent edit the same canvas concurrently without clobbering (OCEAN-258, E10-P3).
/// See [`surface_merge`] for the version-vector / Lamport-clock merge types.
pub mod notices;
pub mod surface_merge;
pub mod turn_notes;

/// Slack canvas protocol — the shared contract for the agent's Slack-canvas-as-
/// playground tool (OCEAN-214). See [`slack_canvas`] for the op/result wire types.
pub mod slack_canvas;

// ---------------------------------------------------------------------------
// Identifiers
// ---------------------------------------------------------------------------

/// Stable identifier for an agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentSessionId(pub Uuid);
impl AgentSessionId {
    pub fn new_v4() -> Self {
        Self(Uuid::new_v4())
    }
    pub fn inner(&self) -> Uuid {
        self.0
    }
}

impl From<Uuid> for AgentSessionId {
    fn from(u: Uuid) -> Self {
        Self(u)
    }
}

impl From<AgentSessionId> for Uuid {
    fn from(id: AgentSessionId) -> Uuid {
        id.0
    }
}

impl std::fmt::Display for AgentSessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Stable identifier for an agent turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentTurnId(pub Uuid);
impl AgentTurnId {
    pub fn new_v4() -> Self {
        Self(Uuid::new_v4())
    }
    pub fn inner(&self) -> Uuid {
        self.0
    }
}

impl From<Uuid> for AgentTurnId {
    fn from(u: Uuid) -> Self {
        Self(u)
    }
}

impl From<AgentTurnId> for Uuid {
    fn from(id: AgentTurnId) -> Uuid {
        id.0
    }
}

impl std::fmt::Display for AgentTurnId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Stable identifier for a single tool call within a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallId(pub Uuid);
impl ToolCallId {
    pub fn new_v4() -> Self {
        Self(Uuid::new_v4())
    }
    pub fn inner(&self) -> Uuid {
        self.0
    }
}

impl From<Uuid> for ToolCallId {
    fn from(u: Uuid) -> Self {
        Self(u)
    }
}

impl From<ToolCallId> for Uuid {
    fn from(id: ToolCallId) -> Uuid {
        id.0
    }
}

impl std::fmt::Display for ToolCallId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Human-readable tool name — matches the tool's registered name.
pub type ToolName = String;

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

/// A coding-agent session.  Sessions are the top-level container for a
/// collaborative operator–agent conversation scoped to a working directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSession {
    pub id: AgentSessionId,
    /// Short title derived from the first user instruction.
    pub title: String,
    /// Working directory the session operates in.
    pub cwd: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Turn that is currently running in this session, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn: Option<AgentTurnId>,
    /// The client this session belongs to
    /// ([`ocean_core::clients::chat_client`]), so clients can render which
    /// surface owns it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_type: Option<String>,
}

// ---------------------------------------------------------------------------
// Turn
// ---------------------------------------------------------------------------

/// Status of an agent turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentTurnStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

/// An agent turn — one operator instruction plus its execution lifecycle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTurn {
    pub id: AgentTurnId,
    pub session_id: AgentSessionId,
    pub prompt: String,
    pub status: AgentTurnStatus,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Request / Response payloads
// ---------------------------------------------------------------------------

/// An image attached to an agent turn (OCEAN-115). Surfaces that can capture a
/// screenshot (e.g. the Chrome extension's `window.__ocean_capture_visible_tab`,
/// OCEAN-92) populate this so the turn carries vision input. The daemon turns
/// each `TurnImage` into a `Content::Image` block on the first user message,
/// which the provider encoders (OCEAN-99: Anthropic/OpenAI/Gemini/Codex) already
/// know how to serialize.
///
/// `TurnImage` is a re-export of `ocean_core::PromptImage` (OCEAN-320). Both
/// types are structurally identical (`mime_type` + `data`); unifying them removes
/// the manual field-by-field conversion in the daemon's `agent_turn` handler.
/// `ocean-core` is the dep-free leaf crate — `sdk → core` is a legal arrow.
pub use ocean_core::PromptImage as TurnImage;
pub use ocean_core::SessionRunState;

/// A single tab as the **client** sees it (OCEAN-40, Phase 2). This is the wire
/// DTO a surface ships with its turn, deliberately decoupled from
/// `ocean_browser::shell::TabInfo` (the server-side CDP snapshot type): the SDK
/// is a dep-free leaf and must not depend on `ocean-browser`, and the extension
/// is the natural source of its *own* tab state. Only the always-cheap shell
/// metadata — url + title + which tab is active — never DOM content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserTab {
    /// The tab's URL.
    pub url: String,
    /// The tab's document title.
    pub title: String,
    /// True for the tab the client considers active/foregrounded.
    #[serde(default)]
    pub active: bool,
}

/// Active-tab / loaded-page browser state attached to a turn (OCEAN-40, Phase 2).
///
/// Surfaces that live inside a browser (the Chrome extension, `client_type ==
/// "surface-extension"`) populate this so the agent can resolve "this tab" /
/// "what's loaded" without a round-trip. At minimum it carries the active tab's
/// url + title; the optional `tabs` list mirrors `ocean_browser::BrowserContext`
/// for surfaces that already have a full shell snapshot. Every field is additive
/// and optional so older payloads (and other `client_type`s) are unaffected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserContext {
    /// URL of the active tab, if one is foregrounded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab_url: Option<String>,
    /// Title of the active tab's loaded document, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab_title: Option<String>,
    /// The full open-tab list when the surface has a shell snapshot to send.
    /// Empty/omitted for surfaces that only know their own active tab.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tabs: Vec<BrowserTab>,
}

/// Per-turn client/browser context (OCEAN-40, Phase 2). Lets a surface ship its
/// live state alongside the prompt so the agent sees which client it is and, for
/// browser surfaces, which tab is active / what's loaded. Additive and optional:
/// every existing client omits it (`client_context: None`) and is unaffected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientContext {
    /// The client surface kind. Mirrors `AgentTurnRequest::client_type` (kept as
    /// a flat field for back-compat); carried here too so the context object is
    /// self-describing.
    #[serde(default)]
    pub client_type: String,
    /// Browser state for in-browser surfaces (e.g. `surface-extension`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<BrowserContext>,
    /// The client renders structural changes before collecting a decision.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub structural_edit_previews: bool,
}

/// What the daemon does after a restart with a turn that the restart cut off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnRestart {
    /// Continue it once, on the same model and with the same settings.
    Resume,
    /// Never run it again. It ends as `interrupted`.
    Stop,
}

/// Request payload for `POST /v1/agent/turns`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentTurnRequest {
    /// Session to submit the turn in.  If omitted a new session is created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<AgentSessionId>,
    /// The operator's instruction.
    pub prompt: String,
    /// Explicit trusted project-command intent; plain prompt text is never parsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_command: Option<ProjectCommandIntent>,
    /// Working directory for the turn.  Required.
    pub cwd: String,
    /// Optional guidance hints passed to the agent (e.g. "focus on tests").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<Vec<String>>,
    /// The project this turn belongs to. When set with an empty `cwd`, the
    /// daemon binds the turn to the project's `workspace_root` — letting a thin
    /// client steer by project id without re-resolving directory paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<uuid::Uuid>,
    /// Names the client that sends the turn, so the agent can tailor responses.
    /// [`ocean_core::clients::CLIENTS`] lists the names Ocean knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_type: Option<String>,
    /// Named folder-as-agent to run this turn (OCEAN folder-as-agent). When set,
    /// the daemon resolves `<agents_root>/<agent>/` and composes that agent's
    /// `instructions.md` as the turn's system prompt, overriding the surface
    /// profile. A name that does not resolve is refused (400
    /// `named_agent_unavailable`). `None` or a blank name keeps the
    /// surface-profile behavior. Discover names via `GET /v1/agents`.
    /// See `docs/specs/folder-as-agent.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Require a named agent with a nonempty exact tool ceiling. A missing name
    /// or tool list and unsupported subprocess capabilities refuse admission;
    /// zero available tool matches refuse execution. This is not caller
    /// authentication or a per-member grant. Omission drops these rules.
    /// Requires a supporting daemon: older servers may ignore this additive field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_named_agent: bool,
    /// Run this turn on the requested model or fail: never on another provider,
    /// whatever failover the daemon or the named agent allows. The failure is
    /// the provider's own error. Another login of the same provider may still
    /// serve the turn. A blank `model_id`, an unknown `role` and a model that its
    /// provider replaced with another (`model_retired`) are refused. The rule
    /// also holds when the daemon continues the turn after a restart. Omission
    /// keeps normal failover. `GET /v1/models` reports
    /// `exact_model: true` on a daemon that honors it; older ones ignore it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exact_model: bool,
    /// Per-turn reasoning effort override. When set, the daemon applies this
    /// `ThinkingLevel` to *this turn only* — it does not mutate the runtime's
    /// global `thinking_level`. `None` leaves the global default in force.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<ThinkingLevel>,
    /// Per-turn / per-session model override (OCEAN-36). When set, the daemon
    /// drives *this turn only* with the given model alias, leaving the runtime's
    /// global model selection untouched. This lets independent client windows
    /// (e.g. two Zed/ACP sessions) each pin their own model without racing each
    /// other through the global `POST /v1/model` swap. `None` falls back to the
    /// global runtime model as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Named model *role* (oh-my-pi-style indirection). A role is a symbolic
    /// name (e.g. `"advisor"`, `"fast"`, `"deep"`) that the daemon resolves to a
    /// concrete model alias through the `[roles]` table in `ocean.toml`. This is
    /// purely a lookup in front of `model_id`: when `role` is set AND `model_id`
    /// is `None`, the daemon resolves `role → alias` and drives the turn with
    /// that alias. An explicit `model_id` always wins over `role`; an unknown or
    /// unconfigured role falls back to the global runtime model, and fails only
    /// an `exact_model` turn. `None` (every existing client) is 100% backward
    /// compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Optional images attached to the turn (OCEAN-115). When present, the daemon
    /// emits one `Content::Image` block per entry alongside the prompt text on the
    /// FIRST user message of the turn, enabling vision end-to-end. Existing clients
    /// that don't send this are unaffected (`#[serde(default)]` → `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<TurnImage>>,
    /// Per-turn secret binding the permission gate to THIS submitter (OCEAN-185,
    /// P0). The client mints a high-entropy token (see
    /// `ocean_core::mint_decision_token`) and sends it here; the daemon binds it
    /// to the turn and every `PermissionRequest` the turn raises, but NEVER echoes
    /// it on the unauthenticated `/v1/events` SSE. The decision POST must replay
    /// the same token or the daemon returns 403 — closing the bypass where a
    /// localhost page sniffs the broadcast `permission_id` and approves a gated
    /// tool. `None` (legacy clients) leaves the turn's gate unbound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_token: Option<String>,
    /// Phase-2 client/browser context (OCEAN-40). When the surface is an
    /// in-browser one (`client_type == "surface-extension"`), it ships the
    /// active-tab url/title (and optionally the full tab list) here so the agent
    /// can see what's loaded without a round-trip. Additive + optional: every
    /// existing client omits it (the flat `client_type` field above is untouched
    /// and remains the back-compat surface selector), so old payloads still
    /// deserialize and other `client_type`s are unaffected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_context: Option<ClientContext>,
    /// Per-turn ceiling on provider model rounds. When set to a positive value,
    /// the agent loop stops after that cap (plus at most one more round for the
    /// summary) and ends with stop reason `"max_turns"` (`"repeat"` when it ends early
    /// because the same step kept repeating). `None` leaves
    /// `OCEAN_AGENT_MAX_TURNS` or the built-in 200-round default in force.
    /// A native CLI (Grok, Cursor, Antigravity) runs rounds of its own, so there every
    /// tool it starts and its answer count, and it is stopped at the cap. Only a value
    /// that the request sets does that, and never in a person's own chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// Per-turn override for the post-turn advisor observer. When present it
    /// wins over the daemon's global `[roles].advisor` config for THIS turn:
    /// `enabled:false` suppresses the advisor even if a global role is set;
    /// `enabled:true` runs it on `model` (or the global advisor role when
    /// `model` is `None`). `None` (every existing client) leaves the global
    /// advisor behavior untouched. Lets a surface toggle the second-opinion
    /// reviewer per session without editing `ocean.toml` + restarting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advisor: Option<AdvisorControl>,
    /// Caller-chosen id for this turn (a random UUID), used as its `turn_id`.
    /// Sending the same request with the same id again returns the first
    /// answer and never starts the work twice; the same id with a different
    /// request is refused as `message_id_conflict`. `None` leaves the turn
    /// without that protection. Send it only when `GET /health` reports
    /// `session_messages` of 1 or more: older daemons ignore the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<AgentTurnId>,
    /// What a person called the work of this chat, such as the title of an
    /// issue. The chat gets it as its title, as if a person had typed it there,
    /// so no model writes one. It never replaces a title that a person gave
    /// before, and a blank one changes nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What happens to a turn with a `message_id` when the daemon restarts
    /// before it ended. `None` means [`OnRestart::Stop`], so a program that does
    /// not know the field never gets a second turn that it did not start. What a
    /// person wrote in a chat client goes on, and can still ask that person, from
    /// `session_messages` 5 on. A turn without a `message_id` is refused when it
    /// sets this. Send it only when `GET /health` reports `session_messages` of 3
    /// or more: older daemons ignore the field and do not echo it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_restart: Option<OnRestart>,
    /// Create the session under this `session_id` when it does not exist yet,
    /// instead of refusing the turn. Needs `session_messages` of 3 or more too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub create_if_missing: bool,
}

/// Per-turn control for the post-turn advisor observer (the fresh-context
/// reviewer that critiques a completed exchange and emits an `advisor`
/// extension event). Ships on [`AgentTurnRequest::advisor`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdvisorControl {
    /// Run the advisor for this turn? `false` suppresses it even when a global
    /// advisor role is configured.
    pub enabled: bool,
    /// Model alias the advisor reviews on. `None` with `enabled:true` falls
    /// back to the global `[roles].advisor` alias; if neither exists the
    /// advisor is skipped (nothing to run on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Response payload for `POST /v1/agent/turns`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTurnResponse {
    pub ok: bool,
    pub turn_id: AgentTurnId,
    pub session_id: AgentSessionId,
    pub status: AgentTurnStatus,
    /// Included so clients can correlate the HTTP response with the SSE stream.
    pub event_id_prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Output token count for the turn. Real provider usage when available,
    /// else an estimate from visible text. `None` on pre-turn error paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// Input (prompt) token count for the turn, summed across rounds.
    /// `None` when the provider reported none or on pre-turn error paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// Cache-read tokens for the turn, when reported by the provider.
    /// `None` on pre-turn error paths or when not reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    /// Output tokens per second (output_tokens / wall time).
    /// `None` on pre-turn error paths or when wall_ms is zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_second: Option<f64>,
    /// Wall-clock duration for the turn in milliseconds.
    /// `None` on pre-turn error paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_ms: Option<u64>,
    /// Provider context measurement for the effective model: the final round,
    /// or the last completed round when results were saved after it (see
    /// [`ContextUsage::source`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<ContextUsage>,
    /// Echo of [`AgentTurnRequest::message_id`]. Absent when the request had
    /// none, or when the daemon does not support it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<AgentTurnId>,
    /// True when an earlier request with the same `message_id` was already
    /// answered: this is that turn, and nothing new was started.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repeated: bool,
    /// Echo of [`AgentTurnRequest::on_restart`]. Absent when the request had
    /// none, or when the daemon does not support it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_restart: Option<OnRestart>,
}

impl AgentTurnResponse {
    /// The answer to a request that started this turn.
    pub fn accepted(turn_id: AgentTurnId, session_id: AgentSessionId) -> Self {
        Self {
            ok: true,
            turn_id,
            session_id,
            status: AgentTurnStatus::Running,
            event_id_prefix: turn_id.to_string()[..8].to_owned(),
            error: None,
            output_tokens: None,
            input_tokens: None,
            cache_read_tokens: None,
            tokens_per_second: None,
            wall_ms: None,
            context_usage: None,
            message_id: None,
            repeated: false,
            on_restart: None,
        }
    }

    /// The answer to a request that started no turn.
    pub fn refused(
        turn_id: AgentTurnId,
        session_id: AgentSessionId,
        error: impl Into<String>,
    ) -> Self {
        Self {
            ok: false,
            status: AgentTurnStatus::Failed,
            error: Some(error.into()),
            ..Self::accepted(turn_id, session_id)
        }
    }
}

/// Request payload for `POST /v1/agent/sessions`.
///
/// Explicit session creation, per `OCEAN_ECOSYSTEM_CONTRACT`: a surface mints
/// the session container (workspace-bound, identity-tagged) *before* posting its
/// first turn, instead of relying on the implicit create-on-turn path. No
/// prompt is run — this only allocates and persists the session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSessionCreateRequest {
    /// Workspace anchor for the session. The daemon resolves this to a git
    /// toplevel when inside a repo, else uses it verbatim.
    pub workspace_root: String,
    /// Optional project this session belongs to. When `workspace_root` is empty,
    /// the daemon falls back to the project's own `workspace_root`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    /// Optional model to pin atomically with session creation: any id
    /// `GET /v1/models` lists, bare or provider-qualified. This avoids a
    /// create-then-PATCH acknowledgement gap before the first turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Names the client the session belongs to, one of
    /// [`ocean_core::clients::CLIENTS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_type: Option<String>,
}

/// Response payload for `POST /v1/agent/sessions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSessionCreateResponse {
    pub session_id: AgentSessionId,
    /// The working directory the session was bound to.
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_type: Option<String>,
    /// Why the session was not created. Present only on a rejection (HTTP
    /// 4xx), where `session_id` and `cwd` are placeholders, not a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentOwningProject {
    pub id: String,
    pub name: String,
}

/// Summary item returned by `GET /v1/agent/sessions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSessionSummary {
    pub id: AgentSessionId,
    pub title: String,
    pub cwd: String,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn: Option<AgentTurnId>,
    /// Client-facing run state of the active turn, derived atomically
    /// with active_turn from the same RequestStatus snapshot.
    /// None when active_turn is None.
    /// Additive, backward-compatible: old clients ignore unknown keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_state: Option<SessionRunState>,
    pub turn_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owning_project: Option<AgentOwningProject>,
    /// The client the session belongs to, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_type: Option<String>,
    /// Display category from `ocean_core::classify_session`
    /// (`chat`, `foreman`, `factory`, `headless`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_kind: Option<String>,
    /// `owner/repo` sub-group for factory sessions, when the cwd names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_group: Option<String>,
}

/// Response payload for `GET /v1/agent/sessions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSessionsResponse {
    pub ok: bool,
    #[serde(default)]
    pub sessions: Vec<AgentSessionSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Pagination cursor for the next page (OCEAN-250): replay as `?cursor=` to
    /// fetch the following page. `None` when this page reached the end of the
    /// list. Additive — older clients that ignore it still get a bounded page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Whether at least one more session exists beyond this page (OCEAN-250).
    #[serde(default)]
    pub has_more: bool,
}

/// Response payload for `GET /v1/agent/sessions/{id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSessionResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<AgentSession>,
    /// Turns in reverse chronological order (newest first).
    #[serde(default)]
    pub turns: Vec<AgentTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Tool primitives
// ---------------------------------------------------------------------------

/// One tool call dispatched by the agent during a turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: ToolCallId,
    pub name: ToolName,
    pub args_json: Value,
}

/// Result of a completed tool call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub ok: bool,
    pub output: String,
    /// Optional structured metadata (exit code, file count, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_json: Option<Value>,
}

// ---------------------------------------------------------------------------
// Event stream
// ---------------------------------------------------------------------------

/// All events emitted on `GET /v1/agent/events` and as SSE data payloads.
///
/// Each event is a JSON object string on a single SSE `data:` line.
/// Clients should ignore unrecognised event kinds to remain forward-compatible.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentTurnEvent {
    /// The turn has started processing.
    TurnStarted {
        turn_id: AgentTurnId,
        session_id: AgentSessionId,
        /// Model id driving this turn (e.g. "deepseek-v4-pro"). Lets clients
        /// show the live model and reflect a mid-session model swap.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// The turn goes on with `effective`, not with the `requested` model: that
    /// provider was not ready, or a model round failed before it showed anything.
    /// It can come before any round, and more than once in a turn. The text and tool
    /// results shown so far stay valid. Surfaces should tell the operator.
    ModelRerouted {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        requested: String,
        effective: String,
        reason: String,
    },
    /// One login for the turn's provider hit its limit before the request
    /// produced anything, and the request moved to the next login for the same
    /// provider and model. `from` and `to` are account labels from the
    /// operator's provider setup, never credentials. `resets_in_secs` is when
    /// `from` is expected back, when the provider said. Surfaces should show
    /// it, so a quietly spent plan is never hidden.
    AccountSwitched {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        provider: String,
        from: String,
        to: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resets_in_secs: Option<u64>,
    },
    /// A provider call failed transiently and is being retried after `delay_ms`.
    ///
    /// Emitted *before* the backoff sleep so a surface can show "reconnecting
    /// (2/8) — connection failed" while the wait is happening. Retries were
    /// previously log-only: on a degraded link a turn could spend minutes
    /// silently reconnecting behind an unchanging "working" indicator, which
    /// reads as a hung agent rather than a bad network.
    ///
    /// `reason` is a short classified phrase from a fixed vocabulary
    /// ("connection failed", "rate limited", "server error", "transient error",
    /// "stream dropped", "provider idle stall", "provider total ceiling") —
    /// never raw provider text. Clients should treat this as
    /// transient status, not transcript content: a turn that recovers emits no
    /// further notice, so surfaces should clear it on the next delta or on
    /// `TurnFinished`.
    ProviderRetrying {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        /// The attempt that just failed (1-based).
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        reason: String,
        /// `"request"` (the HTTP call is being re-issued) or `"round"` (a model
        /// round that broke off or hit a limit is being sent again, after
        /// minutes when finished rounds are at stake).
        scope: String,
    },
    /// A turn is waiting because the disk with its folder does not answer (`phase:
    /// "folder"`), or on a local route while its idle model is loaded (`"load"`), at
    /// the model gate (`"gate"`) or for its first token (`"first_token"`). Sent when
    /// the wait starts and again on an interval.
    /// Transient status, never persisted; clear it on the phase `"over"`, which ends a
    /// wait for the folder, and on the next delta or `TurnFinished`.
    ProviderWaiting {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        phase: String,
        elapsed_s: u64,
        /// Rough queue bucket `"0"`, `"1"` or `"several"`; absent when unknown
        /// or the queue is shared across users.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ahead: Option<String>,
    },
    /// Incremental assistant text delta.  Clients append to their output buffer.
    AssistantTextDelta {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        delta: String,
    },
    /// Incremental assistant thinking delta (extended-thinking models only).
    /// Clients should display this in a separate, collapsed surface from the
    /// main assistant text — it is not part of the public turn output.
    ThinkingDelta {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        delta: String,
    },
    /// A tool call has been dispatched.
    ToolCallStarted {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        call: ToolCall,
        /// Unix time in milliseconds, for a clock while the call runs. Absent for
        /// a call that never ran and from older daemons.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at_ms: Option<u64>,
    },
    /// What a running tool call printed, to be shown until its result is there.
    /// Only a reader of one session that asks with `live_output=1` gets these. They
    /// have no event id and are not replayed, but a reader that joins first gets the
    /// start of every running call again, with its newest text.
    ///
    /// Append a piece that starts where the text ends, and let any other one
    /// replace the text ([`live_output::LiveOutput`] does so). Ignore a piece for a
    /// call that is not running.
    ToolCallChunk {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        call_id: ToolCallId,
        /// Where `chunk` starts in all text sent for this call, in UTF-8 bytes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u64>,
        chunk: String,
    },
    /// A tool call has completed. `result` has the whole output, and replaces what
    /// [`AgentTurnEvent::ToolCallChunk`] showed.
    ToolCallFinished {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        call_id: ToolCallId,
        result: ToolResult,
    },
    /// The turn has ended.
    TurnFinished {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        status: AgentTurnStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// Stable terminal stop reason reported by the runtime (for example
        /// `"completed"`, `"max_turns"`, `"repeat"`, `"cancelled"`, or a failure class).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_reason: Option<String>,
        /// Total provider model rounds executed during this turn, independent
        /// of stored transcript trimming.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_rounds: Option<u32>,
        /// Wall-clock duration for the turn, when known by the daemon.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wall_ms: Option<u64>,
        /// Output token count for the turn. Real provider usage when available,
        /// else an estimate from visible text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_tokens: Option<u64>,
        /// Input (prompt) token count for the turn, summed across rounds, from
        /// real provider usage. Cached tokens are included by some providers;
        /// see `cache_read_tokens` for the breakdown and `total_tokens` for
        /// the authoritative provider footprint. `None`/0 when unreported.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_tokens: Option<u64>,
        /// Cache-read (prompt-cache hit) tokens for the turn, when reported.
        /// This is a provider-reported breakdown and may already be included in
        /// `input_tokens` and `total_tokens`; clients must not add it to either.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_read_tokens: Option<u64>,
        /// Cache-write tokens when reported separately by the provider (for
        /// example Anthropic cache creation). The authoritative provider
        /// footprint is `total_tokens`; clients must not reconstruct it by
        /// summing this field with input/output/cache-read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_write_tokens: Option<u64>,
        /// Provider-reported token footprint summed across the turn's rounds.
        /// It already follows each provider's accounting semantics: cached
        /// tokens are additional for Anthropic and included in input for
        /// providers such as Gemini. `None` means no provider total was
        /// reported; clients must not infer one from the breakdown fields.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_tokens: Option<u64>,
        /// Output tokens per second (output_tokens / wall time).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens_per_second: Option<f64>,
        /// Provider context measurement: the final round, or the last completed
        /// round when results were saved after it (see [`ContextUsage::source`]).
        /// `None` means unknown; clients must not substitute cumulative input
        /// usage or a local estimate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_usage: Option<ContextUsage>,
    },
    /// A session was created as a side-effect of submitting a turn with
    /// `session_id: null`.
    SessionCreated {
        session_id: AgentSessionId,
        title: String,
        cwd: String,
    },
    /// A session's persisted config changed outside a turn (session-config
    /// RPC v1): `PATCH /v1/agent/sessions/{id}/config` re-pinned the session's
    /// model. Surfaces attached to this session should refresh any model
    /// readout; the session's next turn submitted without an explicit
    /// `model_id` (or `role`) runs on this model.
    SessionConfigChanged {
        session_id: AgentSessionId,
        model: String,
        provider: String,
        /// Monotonic persisted config authority; legacy events deserialize at 0.
        #[serde(default)]
        config_revision: u64,
    },
    /// The agent wants the client to mount or update an interactive component.
    /// Clients maintain a component registry per session and render these
    /// as live UI elements (kanban, forms, tables, etc.).
    ComponentRender {
        session_id: AgentSessionId,
        /// Opaque component id chosen by the agent.
        component_id: String,
        /// Component kind: "kanban", "form", "table", "progress", "markdown", etc.
        kind: String,
        /// Component-specific JSON props. Schema defined per-kind in
        /// docs/AGENT_RENDER_PROTOCOL.md.
        props: Value,
        /// If true, overwrite any existing component with this component_id.
        replace: bool,
    },
    /// The agent wants the client to unmount (remove) a previously rendered
    /// component.
    ComponentUnmount {
        session_id: AgentSessionId,
        component_id: String,
    },
    /// A browser tool started (`active: true`) or browser work wound down
    /// (`active: false`). The extension side panel listens for this to
    /// auto-focus while Ocean drives the browser, and release afterward.
    BrowserActivity {
        session_id: AgentSessionId,
        active: bool,
    },
    /// The agent applied one or more validated patches to a canvas surface.
    /// Each patch is carried as a fully-stamped [`SurfacePatchEnvelope`]
    /// (session/surface/canvas/actor/timestamp) so a client can apply it to the
    /// active session's ledger without re-deriving routing context. Scoped to
    /// `session_id` like every other session-bearing event, so a second session
    /// never receives another session's patches.
    ///
    /// [`SurfacePatchEnvelope`]: crate::surface::SurfacePatchEnvelope
    SurfacePatch {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        /// The canvas these patches target. Mirrors each envelope's
        /// `canvas_id`; surfaced at the top level for cheap routing.
        canvas_id: crate::surface::CanvasId,
        /// The applied patches, each stamped into a routing/persistence envelope.
        patches: Vec<crate::surface::SurfacePatchEnvelope>,
    },
    /// The agent emitted a validated `slack_canvas` op (OCEAN-214 / OCEAN-235).
    /// The daemon relays this onto `/v1/agent/events` so the **Slack canvas
    /// bridge** (`ocean-agents`) can round-trip it to the Slack Canvas API. For
    /// the awareness ops (`read`/`list`) the bridge fetches live content and
    /// stamps it back via [`crate::slack_canvas::SlackCanvasResult::fulfilled_read`]
    /// / [`fulfilled_list`](crate::slack_canvas::SlackCanvasResult::fulfilled_list).
    /// Scoped to `session_id` like every other session-bearing event.
    ///
    /// This is the **delivery seam OCEAN-235 wires**: before it, the runtime's
    /// `AgentEvent::SlackCanvas` was dropped by the daemon's relay (`_ => {}`) and
    /// never reached any consumer. The `result` carries the runtime's contracted
    /// pending result so a bridge has both the op to fulfill and the shape to
    /// stamp content into.
    SlackCanvas {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        /// The validated op the agent emitted (`create`/`read`/`update`/`append`/
        /// `list`). The bridge fulfills the awareness ops against Slack.
        op: crate::slack_canvas::SlackCanvasOp,
        /// The runtime's contracted result for this op. For `read`/`list` this is
        /// the pending shape (`fetch_status: pending_bridge`, no content) the
        /// bridge replaces with a fulfilled one.
        result: crate::slack_canvas::SlackCanvasResult,
    },
    /// An operator message steered into the running turn
    /// (`POST /v1/agent/sessions/{id}/steer`) has been delivered: it is now in
    /// the transcript as a user message, after the tool results of the round
    /// that was running when it was sent, and the model's next round answers
    /// it. `steer_id` is the id the steer route returned. A message accepted
    /// but never followed by this event before `TurnFinished` was not run;
    /// the sender should send it as a new turn.
    SteeringDelivered {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        steer_id: String,
        text: String,
    },
    /// One of the owner's hooks (docs/HOOKS.md) stopped something in this turn or
    /// failed. The same failure is told once per turn. Show `message`, a whole line
    /// such as "Hook `block-rm` stopped Bash". It holds neither the hook's command nor
    /// anything that its program printed. Hooks that nobody waits for, such as those
    /// of `TurnEnd`, are only in `GET /v1/hooks`.
    HookRan {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        /// The hook's name, or its event and place such as `Stop#1`.
        hook: String,
        /// Such as `PreToolUse`.
        event: String,
        /// `blocked` or `failed`.
        result: String,
        message: String,
    },
    /// One line for the person about this turn, such as how many older messages did
    /// not fit in what the model got. Show `message` as it is, where it comes. A chat
    /// that is read again has the same line, with the role `notice`.
    Notice {
        session_id: AgentSessionId,
        turn_id: AgentTurnId,
        message: String,
    },
    /// Catch-all for unexpected or extension events (e.g. Longhouse council
    /// events). Includes the raw payload and an optional session scope.
    ///
    /// `scope` controls SSE delivery (see [`AgentTurnEvent::session_id`]):
    /// - `Some(session_id)` — the event belongs to a session and is delivered
    ///   only to subscribers scoped to that session (or the `?all=1` firehose).
    /// - `None` — the event is genuinely global-by-design (e.g. a Longhouse
    ///   council spanning many agents/sessions). It is delivered **only** to
    ///   subscribers who opt into the global stream via `?all=1`, never to
    ///   session-scoped subscribers. This is the Invariant 5 exception.
    Extension {
        extension: String,
        payload: Value,
        /// Optional session this extension event is associated with. When set,
        /// the daemon's SSE filter scopes delivery to that session. When
        /// `None`, the event is council-wide / global and only reaches `?all=1`
        /// subscribers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<AgentSessionId>,
    },
}

impl AgentTurnEvent {
    /// The session this event belongs to, when it carries one. The daemon's SSE
    /// handler uses this to scope a per-subscriber stream to a single session so
    /// two concurrent sessions (for example, Tauri and the Chrome extension)
    /// don't interleave their output into each other's transcript.
    ///
    /// `Extension` events carry an optional `scope`: a session-associated
    /// extension event returns `Some(scope)` and is filtered like any other
    /// session-bearing event; a council-wide one returns `None` and reaches only
    /// `?all=1` subscribers. See [`AgentTurnEvent::Extension`].
    pub fn session_id(&self) -> Option<AgentSessionId> {
        match self {
            AgentTurnEvent::TurnStarted { session_id, .. }
            | AgentTurnEvent::ModelRerouted { session_id, .. }
            | AgentTurnEvent::AccountSwitched { session_id, .. }
            | AgentTurnEvent::ProviderRetrying { session_id, .. }
            | AgentTurnEvent::ProviderWaiting { session_id, .. }
            | AgentTurnEvent::AssistantTextDelta { session_id, .. }
            | AgentTurnEvent::ThinkingDelta { session_id, .. }
            | AgentTurnEvent::ToolCallStarted { session_id, .. }
            | AgentTurnEvent::ToolCallChunk { session_id, .. }
            | AgentTurnEvent::ToolCallFinished { session_id, .. }
            | AgentTurnEvent::TurnFinished { session_id, .. }
            | AgentTurnEvent::SessionCreated { session_id, .. }
            | AgentTurnEvent::SessionConfigChanged { session_id, .. }
            | AgentTurnEvent::ComponentRender { session_id, .. }
            | AgentTurnEvent::ComponentUnmount { session_id, .. }
            | AgentTurnEvent::BrowserActivity { session_id, .. }
            | AgentTurnEvent::SurfacePatch { session_id, .. }
            | AgentTurnEvent::SlackCanvas { session_id, .. }
            | AgentTurnEvent::HookRan { session_id, .. }
            | AgentTurnEvent::Notice { session_id, .. }
            | AgentTurnEvent::SteeringDelivered { session_id, .. } => Some(*session_id),
            AgentTurnEvent::Extension { scope, .. } => *scope,
        }
    }
}

// ---------------------------------------------------------------------------
// Longhouse — non-hierarchical multi-agent coordination (the "underwater
// building" deck renders these). LonghouseEvents ride inside
// `AgentTurnEvent::Extension { extension: "longhouse", payload }` so they
// stream over the existing `/v1/agent/events` SSE contract without breaking
// any client that doesn't understand them. See docs/LONGHOUSE_ORCHESTRATION.md
// and the Living Deck section of the vision doc.
// ---------------------------------------------------------------------------

/// The standing departments of the longhouse. Each is a *federation* — a room
/// in the building, a domain of competence. Queries route to the federation
/// whose domain matches; couriers and the steward of that federation live here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Federation {
    /// Builds & maintains the automations/workflows the other departments run on.
    /// Most council sessions that produce *new capability* convene here.
    Dev,
    /// Notion CRM, outreach, deal motion.
    Sales,
    /// Content Lab — the production pipeline.
    Content,
    /// Campaign Hub — creator ops + the campaign databases.
    Campaign,
    /// Cross-cutting / not yet routed to a department.
    Commons,
}

/// What an agent *is* within the longhouse. The load-bearing split: couriers
/// **exercise** (do the work), stewards **oversee + recall** (watch runs, catch
/// failures, assess, carry human feedback back, can restart/revoke a run).
/// This mirrors the grant/exercise/revoke separation in the orchestration doc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    /// A worker that carries out departmental tasks (draft, clip, update, build).
    Courier,
    /// The department's IT/overseer: watches cron + automation runs, ensures they
    /// fire and recover, assesses results, proposes improvements, relays feedback.
    Steward,
    /// Per-topic: emits the single binding `Converged` — only when the daemon's
    /// own quorum state already says converged. Ratifies, never overrides.
    Firekeeper,
    /// Per-topic: verifies *process* (did competent members weigh in? was quorum
    /// genuinely credentialed?) without voting on content. Can procedurally veto.
    Validator,
}

/// Why a topic was convened — the three entry points into the longhouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConveneTrigger {
    /// A council was convened to deliberate a question.
    Deliberation,
    /// A user (operator) asked for a task or an answer.
    UserRequest,
    /// A scheduled cron / event-driven automation fired.
    Cron,
}

/// A typed mark posted to a topic's blackboard (the stigmergic signal field).
/// Aggregate weight + decay are computed by the daemon, never an LLM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkKind {
    /// A candidate answer / plan.
    Proposal,
    /// Support for a proposal (raises its net weight).
    Endorse,
    /// Opposition to a proposal (cross-inhibition; lowers net weight).
    Inhibit,
    /// A fact / source / tool-result contributed to the deliberation.
    Evidence,
    /// A free-form note.
    Note,
}

/// One member seated in a convened topic. The deck renders one agent sprite per
/// `LonghouseMember`, skinned by `federation` + `role` + `model`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LonghouseMember {
    /// Stable id for this seated agent (for the deck to track its sprite).
    pub agent_id: Uuid,
    /// Which department this agent belongs to.
    pub federation: Federation,
    /// Courier / steward / firekeeper / validator.
    pub role: AgentRole,
    /// Model driving this agent (e.g. "claude-opus-4-7", "kimi-k2.6").
    /// Lets the deck color sprites by provider and shows the model menu live.
    pub model: String,
    /// Human-facing label (e.g. "Sales Courier 3").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// A typed mark on a topic's blackboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub mark_id: Uuid,
    /// The agent that posted it.
    pub author: Uuid,
    pub kind: MarkKind,
    /// For endorse/inhibit/evidence: the proposal this mark targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Uuid>,
    /// Short human-facing summary of the mark's content (the deck shows this on
    /// the blackboard slab; full content lives in the agent's transcript).
    pub summary: String,
}

/// Running tally for one proposal — the daemon-computed "pheromone level".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposalTally {
    pub proposal: Uuid,
    /// Net credential-weighted support (endorse − inhibit), after decay.
    pub net_weight: f32,
}

/// Tokens the model calls of one topic reported. `calls` counts only the calls
/// that reported usage; a call without usage adds nothing and is not guessed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicTokens {
    pub input: u64,
    pub output: u64,
    pub calls: u64,
}

/// Why a topic closed without a single converged answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbortReason {
    /// The hard deadline fired with no clear leader.
    Timeout,
    /// Two+ proposals were irreconcilable.
    Split,
    /// The token budget ceiling was hit.
    BudgetExhausted,
    /// A run was recalled by a steward / operator.
    Recalled,
    /// A lone-proposal field exhausted its bounded rival-generation
    /// escalation: with one hypothesis the sequential decision is never
    /// identifiable, so the topic terminates honestly instead of riding to a
    /// mislabeled `Timeout` or manufacturing a seeded winner. Emitted directly
    /// by the convene loop — never by `force_resolve`.
    InsufficientAlternatives,
}

/// The longhouse coordination events. Carried as the `payload` of
/// `AgentTurnEvent::Extension { extension: "longhouse", .. }`.
///
/// The deck (the underwater-building UI) renders these spatially: a topic is a
/// lit room, members swim in, marks land on the blackboard, the room brightens
/// toward quorum, and `Converged` floods it with light.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "lh_type", rename_all = "snake_case")]
pub enum LonghouseEvent {
    /// A topic opened. The matching department room lights up.
    TopicConvened {
        topic_id: Uuid,
        /// The board this topic deliberates on.
        board_id: Uuid,
        /// Which department room hosts it.
        federation: Federation,
        /// What kind of work this is.
        trigger: ConveneTrigger,
        /// Short human-facing description of the question/task.
        title: String,
        /// Hard deadline (epoch ms) after which the daemon forces resolution.
        deadline_ms: i64,
    },
    /// The members routed into the topic. Sprites spawn, one per member.
    Convened {
        topic_id: Uuid,
        members: Vec<LonghouseMember>,
    },
    /// A member posted a mark to the blackboard.
    MarkPosted { topic_id: Uuid, mark: Mark },
    /// The daemon recomputed quorum after a mark. Drives the room's quorum meter.
    QuorumUpdated {
        topic_id: Uuid,
        tallies: Vec<ProposalTally>,
        /// The current front-runner proposal, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        leader: Option<Uuid>,
        /// 0.0–1.0: how close the leader is to crossing the quorum threshold.
        distance_to_quorum: f32,
    },
    /// A title (firekeeper/validator) was bound to a member for this topic.
    RoleGranted {
        topic_id: Uuid,
        agent_id: Uuid,
        role: AgentRole,
    },
    /// A title was pulled / a member was recalled (the steward/War-Chief action).
    RoleRevoked {
        topic_id: Uuid,
        agent_id: Uuid,
        reason: String,
    },
    /// A member accrued a soft strike (degraded output / ignored the board).
    Warned {
        topic_id: Uuid,
        agent_id: Uuid,
        strike: u8,
        reason: String,
    },
    /// The single binding resolution — emitted by the firekeeper (or the daemon
    /// on the no-tie fast path) only once the daemon's quorum state says so.
    Converged {
        topic_id: Uuid,
        /// The winning proposal.
        decision: Uuid,
        /// Who signed the call (for the immutable decision log).
        by: Uuid,
        /// Tokens the council's model calls reported for this topic.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens: Option<TopicTokens>,
    },
    /// The topic ended without a converged answer.
    Aborted {
        topic_id: Uuid,
        reason: AbortReason,
        /// Tokens the council's model calls reported for this topic.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens: Option<TopicTokens>,
    },
    /// The topic closed; titles return to escrow, the room dims.
    TopicClosed { topic_id: Uuid },
    /// Steward heartbeat about a department's automation/cron runs. Lets the deck
    /// show a department's "are the automations healthy" state outside of any
    /// single deliberation (the steward at its station, runs green/red).
    RunHealth {
        federation: Federation,
        /// Total automation runs the steward is overseeing.
        runs_total: u32,
        /// How many are currently healthy / green.
        runs_healthy: u32,
        /// Optional note (e.g. "restarted nightly clip job").
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

impl LonghouseEvent {
    /// The extension tag used when wrapping this in `AgentTurnEvent::Extension`.
    pub const EXTENSION: &'static str = "longhouse";

    /// Wrap this longhouse event as a council-wide `AgentTurnEvent::Extension`
    /// (no session scope) so it can be published on the existing agent event bus
    /// / `/v1/agent/events` SSE. A Longhouse council spans many agents/sessions,
    /// so by default it has no single owning session: the event reaches only
    /// `?all=1` (global-stream) subscribers — the deck — never an unrelated
    /// session-scoped subscriber. Use [`into_turn_event_scoped`] when a council
    /// IS tied to a specific session/room.
    ///
    /// [`into_turn_event_scoped`]: LonghouseEvent::into_turn_event_scoped
    pub fn into_turn_event(self) -> AgentTurnEvent {
        AgentTurnEvent::Extension {
            extension: Self::EXTENSION.to_string(),
            payload: serde_json::to_value(self).unwrap_or(Value::Null),
            scope: None,
        }
    }

    /// Wrap this longhouse event as an `AgentTurnEvent::Extension` scoped to a
    /// specific session. The daemon's SSE filter then delivers it like any
    /// other session-bearing event: only to subscribers on that session (and
    /// the `?all=1` firehose). Use this when a council is convened on behalf of
    /// one session/room rather than as a standalone, multi-session deliberation.
    pub fn into_turn_event_scoped(self, scope: AgentSessionId) -> AgentTurnEvent {
        AgentTurnEvent::Extension {
            extension: Self::EXTENSION.to_string(),
            payload: serde_json::to_value(self).unwrap_or(Value::Null),
            scope: Some(scope),
        }
    }

    /// Try to extract a `LonghouseEvent` from an `AgentTurnEvent` if it is a
    /// longhouse extension. Returns `None` for any other event (clients ignore
    /// unrecognised extensions). This is what the deck calls on each SSE line.
    pub fn from_turn_event(event: &AgentTurnEvent) -> Option<Self> {
        match event {
            AgentTurnEvent::Extension {
                extension, payload, ..
            } if extension == Self::EXTENSION => serde_json::from_value(payload.clone()).ok(),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Backward-compatibility notes
// ---------------------------------------------------------------------------
// The /v1/agent/* slice is the **product** API.  It replaces the mental model
// of sessions + requests + raw events for TUI/CLI consumers.
//
// Backward-compat map:
//
//   /v1/agent/turns   → equivalent to POST /v1/prompt + implicit session
//   /v1/agent/sessions → equivalent to GET /v1/sessions but with turn metadata
//   /v1/agent/events  → equivalent to GET /v1/events but scoped to AgentTurnEvents
//   GET /v1/requests  → still available; maps to in-flight AgentTurnStatus records
//   GET /v1/sessions  → still available; low-level session persistence view
//   GET /v1/events    → still available; raw OceanEvent stream
//
// V0 policy: all tool calls are foreground-only (no permission ceremony).
// A future /v1/agent/permissions layer can be added without changing events.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_turn_event_serializes_to_tagged_json() {
        let event = AgentTurnEvent::TurnStarted {
            turn_id: AgentTurnId::new_v4(),
            session_id: AgentSessionId::new_v4(),
            model: Some("deepseek-v4-pro".into()),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.starts_with(r#"{"type":"turn_started","#));
        assert!(json.contains("\"turn_id\""));
        assert!(json.contains("\"session_id\""));
    }

    #[test]
    fn legacy_session_config_event_defaults_revision_to_zero() {
        let session_id = AgentSessionId::new_v4();
        let event: AgentTurnEvent = serde_json::from_value(serde_json::json!({
            "type": "session_config_changed",
            "session_id": session_id,
            "model": "legacy-model",
            "provider": "legacy-provider"
        }))
        .expect("legacy event remains readable");
        assert!(matches!(
            event,
            AgentTurnEvent::SessionConfigChanged {
                config_revision: 0,
                ..
            }
        ));
    }

    #[test]
    fn legacy_turn_finished_without_footprint_fields_remains_readable() {
        let event: AgentTurnEvent = serde_json::from_value(serde_json::json!({
            "type": "turn_finished",
            "session_id": AgentSessionId::new_v4(),
            "turn_id": AgentTurnId::new_v4(),
            "status": "completed",
            "error": null,
            "input_tokens": 1500,
            "output_tokens": 30,
            "cache_read_tokens": 1280
        }))
        .expect("legacy turn-finished event remains readable");
        assert!(matches!(
            event,
            AgentTurnEvent::TurnFinished {
                stop_reason: None,
                model_rounds: None,
                cache_write_tokens: None,
                total_tokens: None,
                ..
            }
        ));
    }

    #[test]
    fn turn_finished_round_trips_authoritative_footprint_and_cache_write() {
        let event = AgentTurnEvent::TurnFinished {
            session_id: AgentSessionId::new_v4(),
            turn_id: AgentTurnId::new_v4(),
            status: AgentTurnStatus::Completed,
            error: None,
            stop_reason: Some("max_turns".into()),
            model_rounds: Some(4),
            wall_ms: Some(100),
            output_tokens: Some(50),
            input_tokens: Some(100),
            cache_read_tokens: Some(200),
            cache_write_tokens: Some(512),
            total_tokens: Some(862),
            tokens_per_second: Some(500.0),
            context_usage: None,
        };
        let wire = serde_json::to_value(&event).unwrap();
        assert_eq!(wire["stop_reason"], "max_turns");
        assert_eq!(wire["model_rounds"], 4);
        assert_eq!(wire["cache_write_tokens"], 512);
        assert_eq!(wire["total_tokens"], 862);
        let decoded: AgentTurnEvent = serde_json::from_value(wire).unwrap();
        assert!(matches!(
            decoded,
            AgentTurnEvent::TurnFinished {
                stop_reason: Some(ref reason),
                model_rounds: Some(4),
                cache_write_tokens: Some(512),
                total_tokens: Some(862),
                ..
            } if reason == "max_turns"
        ));
    }

    #[test]
    fn session_id_accessor_extracts_session_for_filtering() {
        // The daemon's per-session SSE filter relies on this accessor. A
        // session-bearing event returns its id; a council-wide Extension (no
        // scope) returns None (global-by-design, `?all=1` only); a scoped
        // Extension returns its scope and is filtered like any session event.
        let sid = AgentSessionId::new_v4();
        let started = AgentTurnEvent::TurnStarted {
            turn_id: AgentTurnId::new_v4(),
            session_id: sid,
            model: None,
        };
        assert_eq!(started.session_id(), Some(sid));

        let delta = AgentTurnEvent::AssistantTextDelta {
            session_id: sid,
            turn_id: AgentTurnId::new_v4(),
            delta: "hi".into(),
        };
        assert_eq!(delta.session_id(), Some(sid));

        // Council-wide extension: no scope -> None.
        let ext = AgentTurnEvent::Extension {
            extension: "longhouse".into(),
            payload: serde_json::json!({}),
            scope: None,
        };
        assert_eq!(ext.session_id(), None);

        // Session-scoped extension: returns its scope for filtering.
        let scoped = AgentTurnEvent::Extension {
            extension: "longhouse".into(),
            payload: serde_json::json!({}),
            scope: Some(sid),
        };
        assert_eq!(scoped.session_id(), Some(sid));
    }

    #[test]
    fn longhouse_event_rides_extension_and_round_trips() {
        let topic = Uuid::new_v4();
        let ev = LonghouseEvent::TopicConvened {
            topic_id: topic,
            board_id: Uuid::new_v4(),
            federation: Federation::Sales,
            trigger: ConveneTrigger::UserRequest,
            title: "status of the Warner campaign".into(),
            deadline_ms: 1_700_000_000_000,
        };
        // Wrap into the SSE-carried AgentTurnEvent::Extension.
        let wrapped = ev.clone().into_turn_event();
        match &wrapped {
            AgentTurnEvent::Extension { extension, .. } => {
                assert_eq!(extension, "longhouse");
            }
            _ => panic!("expected Extension"),
        }
        // It serializes as a normal agent event (so SSE clients see it).
        let json = serde_json::to_string(&wrapped).unwrap();
        assert!(json.contains(r#""type":"extension""#));
        assert!(json.contains(r#""lh_type":"topic_convened""#));
        assert!(json.contains("Warner"));

        // The deck extracts it back; unrelated events return None.
        let back = LonghouseEvent::from_turn_event(&wrapped).expect("should extract");
        match back {
            LonghouseEvent::TopicConvened {
                federation,
                trigger,
                ..
            } => {
                assert_eq!(federation, Federation::Sales);
                assert_eq!(trigger, ConveneTrigger::UserRequest);
            }
            _ => panic!("wrong variant"),
        }
        let not_lh = AgentTurnEvent::TurnStarted {
            turn_id: AgentTurnId::new_v4(),
            session_id: AgentSessionId::new_v4(),
            model: None,
        };
        assert!(LonghouseEvent::from_turn_event(&not_lh).is_none());
    }

    /// Wire-compat pin: this is a byte-for-byte frame captured off
    /// `GET /v1/agent/events` from a live daemon whose provider endpoint was
    /// unreachable. Clients (TUI, ACP, surface) decode exactly this, so the
    /// field names are load-bearing — renaming one silently blinds every surface
    /// to reconnects again, which is the whole failure this event exists to fix.
    #[test]
    fn captured_provider_retrying_frame_decodes() {
        let captured = r#"{"type":"provider_retrying","session_id":"4d37366c-dd8e-44d7-81d9-672410d5d57c","turn_id":"68e68440-3bc4-482a-8aff-d16ce287594e","attempt":1,"max_attempts":4,"delay_ms":400,"reason":"connection failed","scope":"request"}"#;

        let event: AgentTurnEvent = serde_json::from_str(captured).expect("captured frame decodes");

        let AgentTurnEvent::ProviderRetrying {
            attempt,
            max_attempts,
            delay_ms,
            reason,
            scope,
            ..
        } = event
        else {
            panic!("expected ProviderRetrying");
        };
        assert_eq!((attempt, max_attempts, delay_ms), (1, 4, 400));
        assert_eq!(reason, "connection failed");
        assert_eq!(scope, "request");
    }

    #[test]
    fn captured_provider_waiting_frame_decodes() {
        let captured = r#"{"type":"provider_waiting","session_id":"7b6c1f0e-5c0a-4a53-9a43-0d1f0a4f2b11","turn_id":"0b2a3c4d-1111-4222-8333-444455556666","phase":"gate","elapsed_s":30,"ahead":"several"}"#;
        let AgentTurnEvent::ProviderWaiting {
            phase,
            elapsed_s,
            ahead,
            ..
        } = serde_json::from_str(captured).expect("captured frame decodes")
        else {
            panic!("expected ProviderWaiting");
        };
        assert_eq!((phase.as_str(), elapsed_s), ("gate", 30));
        assert_eq!(ahead.as_deref(), Some("several"));

        let no_ahead = captured.replace(r#","ahead":"several""#, "");
        let AgentTurnEvent::ProviderWaiting { ahead, .. } =
            serde_json::from_str(&no_ahead).expect("frame without ahead decodes")
        else {
            panic!("expected ProviderWaiting");
        };
        assert_eq!(ahead, None);
    }

    #[test]
    fn agent_turn_event_deserializes_round_trip() {
        let event = AgentTurnEvent::ToolCallFinished {
            session_id: AgentSessionId::new_v4(),
            turn_id: AgentTurnId::new_v4(),
            call_id: ToolCallId::new_v4(),
            result: ToolResult {
                ok: true,
                output: "hello world".into(),
                metadata_json: None,
            },
        };
        let json = serde_json::to_string(&event).unwrap();
        let back: AgentTurnEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, AgentTurnEvent::ToolCallFinished { .. }));
    }

    /// Invariant-5 / OCEAN-54 foundation: **every** `AgentTurnEvent` variant must
    /// survive a JSON serialize → deserialize round-trip *and* report the same
    /// session scope through `session_id()` afterward. The daemon's per-session
    /// SSE filter routes purely on `session_id()`; if any variant lost or
    /// mis-reported its scope across the wire, that filter would leak one
    /// session's events into another's transcript (or drop them entirely). This
    /// test enumerates all variants so a newly-added one without a `session_id`
    /// (or with a broken accessor arm) trips the exhaustiveness `match` below and
    /// fails to compile / round-trip, forcing the author to wire it in.
    #[test]
    fn every_agent_turn_event_variant_round_trips_with_session_id() {
        let sid = AgentSessionId::new_v4();
        let tid = AgentTurnId::new_v4();
        let cid = ToolCallId::new_v4();

        // One instance of every variant, each stamped with the SAME known
        // session (or scope), so the post-round-trip assertion is unambiguous.
        let session_scoped: Vec<AgentTurnEvent> = vec![
            AgentTurnEvent::TurnStarted {
                turn_id: tid,
                session_id: sid,
                model: Some("deepseek-v4-pro".into()),
            },
            AgentTurnEvent::ProviderRetrying {
                session_id: sid,
                turn_id: tid,
                attempt: 2,
                max_attempts: 8,
                delay_ms: 800,
                reason: "connection failed".into(),
                scope: "request".into(),
            },
            AgentTurnEvent::AssistantTextDelta {
                session_id: sid,
                turn_id: tid,
                delta: "hello".into(),
            },
            AgentTurnEvent::ThinkingDelta {
                session_id: sid,
                turn_id: tid,
                delta: "thinking…".into(),
            },
            AgentTurnEvent::ToolCallStarted {
                session_id: sid,
                turn_id: tid,
                call: ToolCall {
                    id: cid.clone(),
                    name: "read".into(),
                    args_json: serde_json::json!({"path": "/tmp/x"}),
                },
                started_at_ms: None,
            },
            AgentTurnEvent::ToolCallChunk {
                session_id: sid,
                turn_id: tid,
                call_id: cid.clone(),
                offset: Some(0),
                chunk: "partial".into(),
            },
            AgentTurnEvent::ToolCallFinished {
                session_id: sid,
                turn_id: tid,
                call_id: cid,
                result: ToolResult {
                    ok: true,
                    output: "done".into(),
                    metadata_json: None,
                },
            },
            AgentTurnEvent::TurnFinished {
                session_id: sid,
                turn_id: tid,
                status: AgentTurnStatus::Completed,
                error: None,
                stop_reason: None,
                model_rounds: None,
                wall_ms: Some(1234),
                output_tokens: Some(42),
                input_tokens: Some(100),
                cache_read_tokens: Some(10),
                cache_write_tokens: None,
                total_tokens: None,
                tokens_per_second: Some(33.5),
                context_usage: None,
            },
            AgentTurnEvent::SessionCreated {
                session_id: sid,
                title: "new session".into(),
                cwd: "/home/user/project".into(),
            },
            AgentTurnEvent::ComponentRender {
                session_id: sid,
                component_id: "kanban-1".into(),
                kind: "kanban".into(),
                props: serde_json::json!({"columns": []}),
                replace: false,
            },
            AgentTurnEvent::ComponentUnmount {
                session_id: sid,
                component_id: "kanban-1".into(),
            },
            AgentTurnEvent::BrowserActivity {
                session_id: sid,
                active: true,
            },
            AgentTurnEvent::SurfacePatch {
                session_id: sid,
                turn_id: tid,
                canvas_id: crate::surface::CanvasId::new("canvas:main"),
                patches: vec![crate::surface::SurfacePatchEnvelope {
                    patch_id: crate::surface::PatchId::new("patch-1"),
                    session_id: sid,
                    surface_id: crate::surface::SurfaceId::new("surface:local"),
                    canvas_id: crate::surface::CanvasId::new("canvas:main"),
                    actor: crate::surface::ActorRef::agent(None),
                    created_at_ms: 1234,
                    patch: crate::surface::SurfacePatch::Select {
                        ids: vec![crate::surface::ComponentId::new("c-1")],
                    },
                    // Select is not a per-component LWW op (target_component()==None),
                    // so it carries no merge version.
                    version: None,
                }],
            },
            // Session-scoped SlackCanvas: a pending `read` (OCEAN-235) carrying its
            // session — exercises serde round-trip of the new variant + result.
            AgentTurnEvent::SlackCanvas {
                session_id: sid,
                turn_id: tid,
                op: crate::slack_canvas::SlackCanvasOp::Read {
                    canvas_id: crate::slack_canvas::SlackCanvasId::new("F0123ABCD"),
                },
                result: crate::slack_canvas::SlackCanvasResult::pending_read(
                    crate::slack_canvas::SlackCanvasId::new("F0123ABCD"),
                ),
            },
            AgentTurnEvent::SteeringDelivered {
                session_id: sid,
                turn_id: tid,
                steer_id: "steer-1".into(),
                text: "also check the tests".into(),
            },
            AgentTurnEvent::HookRan {
                session_id: sid,
                turn_id: tid,
                hook: "block-rm".into(),
                event: "PreToolUse".into(),
                result: "blocked".into(),
                message: "Hook `block-rm` stopped Bash".into(),
            },
            AgentTurnEvent::Notice {
                session_id: sid,
                turn_id: tid,
                message: "3 older messages left out".into(),
            },
            // Session-config RPC v1: a config pin announced on the session's
            // stream — scoped like every other session-bearing event.
            AgentTurnEvent::SessionConfigChanged {
                session_id: sid,
                model: "deepseek-v4-pro".into(),
                provider: "deepseek".into(),
                config_revision: 7,
            },
            // Session-scoped Extension: behaves like any session-bearing event.
            AgentTurnEvent::Extension {
                extension: "longhouse".into(),
                payload: serde_json::json!({"k": "v"}),
                scope: Some(sid),
            },
        ];

        // Exhaustiveness guard: if a new variant is added without being listed
        // above, this match fails to compile until the author handles it.
        for ev in &session_scoped {
            #[allow(clippy::match_same_arms)]
            match ev {
                AgentTurnEvent::TurnStarted { .. }
                | AgentTurnEvent::ModelRerouted { .. }
                | AgentTurnEvent::AccountSwitched { .. }
                | AgentTurnEvent::ProviderRetrying { .. }
                | AgentTurnEvent::ProviderWaiting { .. }
                | AgentTurnEvent::AssistantTextDelta { .. }
                | AgentTurnEvent::ThinkingDelta { .. }
                | AgentTurnEvent::ToolCallStarted { .. }
                | AgentTurnEvent::ToolCallChunk { .. }
                | AgentTurnEvent::ToolCallFinished { .. }
                | AgentTurnEvent::TurnFinished { .. }
                | AgentTurnEvent::SessionCreated { .. }
                | AgentTurnEvent::SessionConfigChanged { .. }
                | AgentTurnEvent::ComponentRender { .. }
                | AgentTurnEvent::ComponentUnmount { .. }
                | AgentTurnEvent::BrowserActivity { .. }
                | AgentTurnEvent::SurfacePatch { .. }
                | AgentTurnEvent::SlackCanvas { .. }
                | AgentTurnEvent::SteeringDelivered { .. }
                | AgentTurnEvent::HookRan { .. }
                | AgentTurnEvent::Notice { .. }
                | AgentTurnEvent::Extension { .. } => {}
            }
        }

        for ev in session_scoped {
            // Pre-round-trip scope (the source of truth).
            let want = ev.session_id();
            assert_eq!(
                want,
                Some(sid),
                "every session-scoped variant must report the stamped session: {ev:?}"
            );

            // Serialize → deserialize, then re-check the scope on the rebuilt
            // value: the wire format must preserve session_id for routing.
            let json = serde_json::to_string(&ev).expect("serialize");
            let back: AgentTurnEvent =
                serde_json::from_str(&json).expect("deserialize round-trips");
            assert_eq!(
                back.session_id(),
                Some(sid),
                "session_id must survive the JSON round-trip for {json}"
            );
        }

        // The Invariant-5 exception: a council-wide Extension has NO scope. It is
        // global-by-design and reaches only `?all=1` subscribers — never a
        // session-scoped one. session_id() returns None before and after the
        // round-trip.
        let global = AgentTurnEvent::Extension {
            extension: "longhouse".into(),
            payload: serde_json::json!({"council": "dev"}),
            scope: None,
        };
        assert_eq!(global.session_id(), None, "council-wide event has no scope");
        let json = serde_json::to_string(&global).unwrap();
        let back: AgentTurnEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back.session_id(),
            None,
            "the None scope (global-by-design) must survive the round-trip"
        );
    }

    #[test]
    fn agent_turn_request_serde() {
        let req = AgentTurnRequest {
            project_command: None,
            session_id: None,
            prompt: "list the src directory".into(),
            cwd: "/home/user/project".into(),
            guidance: Some(vec!["be concise".into()]),
            project_id: None,
            client_type: Some("surface-web".into()),
            thinking_level: Some(ThinkingLevel::High),
            model_id: None,
            role: None,
            images: None,
            decision_token: None,
            agent: None,
            require_named_agent: false,
            exact_model: false,
            client_context: None,
            max_turns: Some(3),
            advisor: None,
            ..Default::default()
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains("\"prompt\""));
        assert!(json.contains("\"cwd\""));
        // `ThinkingLevel` serializes lowercase (see ocean_protocol::ThinkingLevel).
        assert!(json.contains("\"thinking_level\":\"high\""));
        assert!(json.contains("\"max_turns\":3"));
        let back: AgentTurnRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.prompt, "list the src directory");
        assert_eq!(back.thinking_level, Some(ThinkingLevel::High));
        assert_eq!(back.max_turns, Some(3));
    }

    #[test]
    fn project_command_intent_round_trip_and_strict_fields() {
        let mut req: AgentTurnRequest = serde_json::from_value(serde_json::json!({
            "prompt": "/review", "cwd": "/tmp"
        }))
        .unwrap();
        assert!(req.project_command.is_none());
        assert!(serde_json::to_value(&req)
            .unwrap()
            .get("project_command")
            .is_none());
        let intent = serde_json::json!({"root": "/tmp", "name": "/review", "arguments": "  $ARGUMENTS @literal"});
        req.project_command = Some(serde_json::from_value(intent.clone()).unwrap());
        let encoded = serde_json::to_value(&req).unwrap();
        let back: AgentTurnRequest = serde_json::from_value(encoded).unwrap();
        assert_eq!(
            serde_json::to_value(back.project_command.unwrap()).unwrap(),
            intent
        );
        let mut unknown = intent.clone();
        unknown["model"] = "untrusted".into();
        assert!(serde_json::from_value::<ProjectCommandIntent>(unknown).is_err());
        let mut missing = intent;
        missing.as_object_mut().unwrap().remove("arguments");
        assert!(serde_json::from_value::<ProjectCommandIntent>(missing).is_err());
    }

    #[test]
    fn agent_turn_request_required_named_agent_round_trip_and_legacy_default() {
        let legacy: AgentTurnRequest = serde_json::from_value(serde_json::json!({
            "prompt": "inspect", "cwd": "/tmp", "agent": "reader"
        }))
        .unwrap();
        assert!(!legacy.require_named_agent);
        assert!(serde_json::to_value(&legacy)
            .unwrap()
            .get("require_named_agent")
            .is_none());
        let strict: AgentTurnRequest = serde_json::from_value(serde_json::json!({
            "prompt": "inspect", "cwd": "/tmp", "agent": "reader", "require_named_agent": true
        }))
        .unwrap();
        let encoded = serde_json::to_value(&strict).unwrap();
        assert_eq!(encoded["require_named_agent"], true);
        assert!(
            serde_json::from_value::<AgentTurnRequest>(encoded)
                .unwrap()
                .require_named_agent
        );
    }

    #[test]
    fn agent_turn_request_exact_model_round_trip_and_legacy_wire() {
        let wire = serde_json::json!({
            "prompt": "inspect", "cwd": "/tmp", "model_id": "deepseek-v4-pro"
        });
        let mut req: AgentTurnRequest = serde_json::from_value(wire.clone()).unwrap();
        assert!(!req.exact_model);
        assert_eq!(serde_json::to_value(&req).unwrap(), wire);
        req.exact_model = true;
        let encoded = serde_json::to_value(&req).unwrap();
        assert_eq!(encoded["exact_model"], true);
        assert!(
            serde_json::from_value::<AgentTurnRequest>(encoded)
                .unwrap()
                .exact_model
        );
    }

    #[test]
    fn agent_turn_request_thinking_level_omitted_when_none() {
        // The per-turn override is optional; when unset the field must not
        // appear on the wire, so existing clients are unaffected.
        let req = AgentTurnRequest {
            project_command: None,
            session_id: None,
            prompt: "hi".into(),
            cwd: "/tmp".into(),
            guidance: None,
            project_id: None,
            client_type: None,
            thinking_level: None,
            model_id: None,
            role: None,
            images: None,
            decision_token: None,
            agent: None,
            require_named_agent: false,
            exact_model: false,
            client_context: None,
            max_turns: None,
            advisor: None,
            ..Default::default()
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(!json.contains("thinking_level"));
        // client_context is skip_serializing_if = "Option::is_none" too.
        assert!(!json.contains("client_context"));
        // model_id is also skip_serializing_if = "Option::is_none".
        assert!(!json.contains("model_id"));
        // images is skip_serializing_if = "Option::is_none" too.
        assert!(!json.contains("images"));
        assert!(!json.contains("max_turns"));
    }

    #[test]
    fn agent_turn_request_old_payload_without_client_context_still_deserializes() {
        // OCEAN-40 back-compat: a payload minted by a pre-Phase-2 client carries
        // NO `client_context` field. It must still deserialize, with the field
        // defaulting to `None` — existing clients are unaffected.
        let old_payload = r#"{
            "prompt": "list the src directory",
            "cwd": "/home/user/project",
            "client_type": "surface-extension"
        }"#;
        let req: AgentTurnRequest = serde_json::from_str(old_payload).unwrap();
        assert_eq!(req.prompt, "list the src directory");
        assert_eq!(req.client_type.as_deref(), Some("surface-extension"));
        assert!(
            req.client_context.is_none(),
            "missing client_context must default to None for back-compat"
        );
        assert_eq!(req.max_turns, None);
    }

    #[test]
    fn message_fields_are_absent_unless_set() {
        let id = Uuid::new_v4();
        let turn = serde_json::json!({ "prompt": "hi", "cwd": "/tmp" });
        let answer = serde_json::json!({
            "ok": true,
            "turn_id": id,
            "session_id": id,
            "status": "running",
            "event_id_prefix": "",
        });
        let mut request: AgentTurnRequest = serde_json::from_value(turn.clone()).unwrap();
        let mut response: AgentTurnResponse = serde_json::from_value(answer.clone()).unwrap();
        assert_eq!((request.message_id, response.message_id), (None, None));
        assert_eq!((request.on_restart, response.on_restart), (None, None));
        assert!(!request.create_if_missing);
        assert!(!response.repeated);
        assert_eq!(serde_json::to_value(&request).unwrap(), turn);
        assert_eq!(serde_json::to_value(&response).unwrap(), answer);

        request.message_id = Some(AgentTurnId(id));
        request.on_restart = Some(OnRestart::Stop);
        request.create_if_missing = true;
        response.message_id = Some(AgentTurnId(id));
        response.repeated = true;
        response.on_restart = Some(OnRestart::Resume);
        let request_json = serde_json::to_value(&request).unwrap();
        let response_json = serde_json::to_value(&response).unwrap();
        assert_eq!(request_json["message_id"], id.to_string());
        assert_eq!(request_json["on_restart"], "stop");
        assert_eq!(request_json["create_if_missing"], true);
        assert_eq!(response_json["message_id"], id.to_string());
        assert_eq!(response_json["repeated"], true);
        assert_eq!(response_json["on_restart"], "resume");
    }

    #[test]
    fn an_accepted_and_a_refused_turn_name_the_turn_and_nothing_else() {
        let turn_id = AgentTurnId(Uuid::new_v4());
        let session_id = AgentSessionId(Uuid::new_v4());
        let mut expected = serde_json::json!({
            "ok": true,
            "turn_id": turn_id,
            "session_id": session_id,
            "status": "running",
            "event_id_prefix": turn_id.to_string()[..8],
        });
        let accepted = AgentTurnResponse::accepted(turn_id, session_id);
        assert_eq!(serde_json::to_value(accepted).unwrap(), expected);

        expected["ok"] = false.into();
        expected["status"] = "failed".into();
        expected["error"] = "busy".into();
        let refused = AgentTurnResponse::refused(turn_id, session_id, "busy");
        assert_eq!(serde_json::to_value(refused).unwrap(), expected);
    }

    #[test]
    fn agent_turn_request_with_browser_context_round_trips() {
        // OCEAN-40: a Phase-2 extension turn carrying active-tab browser context
        // must survive a serialize → deserialize round-trip with every field
        // intact, and the flat `client_type` selector must remain alongside it.
        let req = AgentTurnRequest {
            project_command: None,
            session_id: None,
            prompt: "summarize this tab".into(),
            cwd: "/home/user/project".into(),
            guidance: None,
            project_id: None,
            client_type: Some("surface-extension".into()),
            thinking_level: None,
            model_id: None,
            role: None,
            images: None,
            decision_token: None,
            agent: None,
            require_named_agent: false,
            exact_model: false,
            client_context: Some(ClientContext {
                client_type: "surface-extension".into(),
                structural_edit_previews: false,
                browser: Some(BrowserContext {
                    active_tab_url: Some("https://example.com/article".into()),
                    active_tab_title: Some("An Example Article".into()),
                    tabs: vec![
                        BrowserTab {
                            url: "https://example.com/article".into(),
                            title: "An Example Article".into(),
                            active: true,
                        },
                        BrowserTab {
                            url: "https://news.example.org".into(),
                            title: "Example News".into(),
                            active: false,
                        },
                    ],
                }),
            }),
            max_turns: None,
            advisor: None,
            ..Default::default()
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains("\"client_context\""));
        assert!(json.contains("\"active_tab_url\":\"https://example.com/article\""));
        // The flat back-compat selector is still present alongside the new object.
        assert!(json.contains("\"client_type\":\"surface-extension\""));

        let back: AgentTurnRequest = serde_json::from_str(&json).unwrap();
        let ctx = back.client_context.expect("client_context round-trips");
        assert_eq!(ctx.client_type, "surface-extension");
        let browser = ctx.browser.expect("browser context round-trips");
        assert_eq!(
            browser.active_tab_url.as_deref(),
            Some("https://example.com/article")
        );
        assert_eq!(
            browser.active_tab_title.as_deref(),
            Some("An Example Article")
        );
        assert_eq!(browser.tabs.len(), 2);
        assert!(browser.tabs[0].active);
        assert!(!browser.tabs[1].active);
        // The flat client_type selector survives unchanged.
        assert_eq!(back.client_type.as_deref(), Some("surface-extension"));
    }

    #[test]
    fn structural_edit_previews_require_explicit_client_opt_in() {
        let mut ctx: ClientContext =
            serde_json::from_str(r#"{"client_type":"surface-web"}"#).unwrap();
        assert!(!ctx.structural_edit_previews);
        assert!(serde_json::to_value(&ctx)
            .unwrap()
            .get("structural_edit_previews")
            .is_none());
        ctx.structural_edit_previews = true;
        let restored: ClientContext =
            serde_json::from_value(serde_json::to_value(ctx).unwrap()).unwrap();
        assert!(restored.structural_edit_previews);
    }

    #[test]
    fn browser_context_empty_tabs_are_omitted_on_the_wire() {
        // An active-tab-only context (no full tab list) must not emit an empty
        // `tabs` array — keeps the wire minimal and additive.
        let ctx = ClientContext {
            client_type: "surface-extension".into(),
            structural_edit_previews: false,
            browser: Some(BrowserContext {
                active_tab_url: Some("https://example.com".into()),
                active_tab_title: None,
                tabs: Vec::new(),
            }),
        };
        let json = serde_json::to_string(&ctx).unwrap();
        assert!(!json.contains("\"tabs\""));
        assert!(!json.contains("active_tab_title"));
        assert!(json.contains("\"active_tab_url\""));
    }

    #[test]
    fn agent_session_id_display() {
        let id = AgentSessionId::new_v4();
        let s = id.to_string();
        assert_eq!(s.len(), 36); // standard UUID string
    }
}

/// Ocean-native names are reserved even when a foreign template uses that name.
pub const NATIVE_SLASH_NAMES: &[&str] = &[
    "/new",
    "/stop",
    "/abort",
    "/jobs",
    "/restart",
    "/resume",
    "/sessions",
    "/rewind",
    "/web",
    "/desk",
    "/beam",
    "/connect",
    "/devices",
    "/models",
    "/rename",
    "/model",
    "/thinking",
    "/now",
    "/advisor",
    "/login",
    "/logout",
    "/cd",
    "/files",
    "/flow",
    "/graph",
    "/board",
    "/terminal",
    "/settings",
    "/permissions",
    "/image",
    "/providers",
    "/copy",
    "/clear",
    "/pinned",
    "/help",
    "/quit",
    "/compact",
    "/context",
    "/diff",
    "/spend",
    "/lsp",
    "/status",
    "/mcp",
    "/rules",
    "/memory",
    "/extensions",
    "/goal",
    "/handoff",
];

/// Display-only catalog. Template bodies remain under Ocean OS authority.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectCommandCatalog {
    pub root: String,
    pub commands: Vec<ProjectCommandEntry>,
    pub diagnostics: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectCommandEntry {
    pub name: String,
    pub source: String,
    pub description: String,
}

/// Explicit invocation using the canonical root returned by the catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCommandIntent {
    pub root: String,
    pub name: String,
    pub arguments: String,
}
