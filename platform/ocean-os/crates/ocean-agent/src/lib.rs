use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Instant,
};

use anyhow::Context;
use async_trait::async_trait;
use ocean_core::{
    clients::{self, HarnessProfile, ProfileSource},
    HandoffFile, ImageMeta, PendingContinuation, PermissionMode, Project, ProjectId, PromptImage,
    PromptRequest, PromptResponse, RequestId, RulesFile, SessionDetail, SessionDiff, SessionGoal,
    SessionGoalUpdate, SessionId, SessionRunState, SessionSummary, SessionToolContext,
    SessionTranscriptEntry, TokenUsage, TURN_ORIGIN_CONTINUATION, TURN_ORIGIN_ROOM,
};
use ocean_protocol::{AssistantMessage, Content, Message, Model, StopReason, Usage};
use ocean_providers::{
    account_key, resolve_provider_config, ProviderConfig, ProviderId, ProviderReadiness,
    RefusalObservation, RefusalStore, SecretString, UnreadyReason,
};
// Re-export the model catalogue (and the env snapshot readiness reads from) so
// the daemon can serve a picker without taking a direct ocean-providers
// dependency.
pub use ocean_providers::{
    known_models, known_models_with_readiness, KnownModel, ProviderEnv, ReadyModel,
};
use ocean_runtime::{
    estimate_with_images, run_agent_with_history, tools::grep::SearchEngine, AgentConfig,
    AgentError, AgentEvent, BuiltinProvider, CapabilityProvider, CapabilityRegistry,
    PermissionDecision, PermissionPolicy, SessionContext, SharedTool,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
/// The stored session record, re-exported so callers of
/// [`AgentRuntime::interrupted_turn_sessions`] can read a candidate without a
/// dependency on the private `session` module.
pub use session::{
    FileEdits, Session as StoredSession, SessionGoalError, SessionWindow, SessionWork, TitleSource,
    SESSION_GOAL_MAX_BYTES,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

mod account_pool;
pub use account_pool::{account_is_rejected, cooling_accounts, CoolingAccount};
mod config;
pub use config::{
    DaemonConfig, DeleteGuardSection, McpSection, OffshoreSection, SearchAdapter,
    SearchProviderConfig, VoiceSection, VoiceSttConfig, VoiceTtsConfig, WebSearchConfig,
};
mod settings;
pub use settings::{Settings, SettingsProblem};
/// Bounded, attributed read-only projection of one completed turn's tool
/// activity, for the daemon's post-turn advisor observer (OMP/AD01).
pub mod advisor_activity;
/// Filesystem-first agent definitions (folder = agent). Module-qualified to
/// avoid colliding with `ocean_runtime::AgentConfig`; refer to the folder-agent
/// config as `agentdir::AgentConfig`.
pub mod agentdir;
mod context_record;
mod durable;
mod handoff;
pub use handoff::HandoffError;
mod memory_tools;
pub mod settings_file;
mod turn_hooks;
mod web_search;
pub use memory_tools::{
    list_memories, AdmittedRoomMemory, MemoryView, RoomMemoryAuthority, RoomMemoryAuthorityError,
};
pub use ocean_memory::RoomMemoryAdmission;
use turn_hooks::TurnHooks;
pub use turn_hooks::TurnNotices;
mod oauth_refresh;
pub use oauth_refresh::ensure_native_claude_fresh;
/// Refresh an expiring provider OAuth block before a provider-specific
/// operation that does not run through the normal turn lifecycle.
pub async fn ensure_oauth_provider_fresh(auth_file: &Path, provider_block: &str) {
    oauth_refresh::ensure_provider_fresh(auth_file, provider_block).await;
}
pub use agentdir::{AgentDef, ResolveError as AgentDirResolveError};
mod project;
pub use project::{git_head_info, WorktreeInfo};
mod room_history;
mod room_mail;
mod room_resources;
pub use room_history::{
    AdmittedRoomHistory, RoomHistoryAdmission, RoomHistoryAuthorKind, RoomHistoryPage,
    RoomHistoryRequest, RoomHistoryRow, RoomHistoryScope, RoomHistorySource,
    RoomHistorySourceError,
};
pub use room_mail::{
    AdmittedRoomMail, MailListRequest, MailMessage, MailPage, MailSearchRequest, MailThread,
    RoomMailAdmission, RoomMailError, RoomMailScope, RoomMailSource, MAIL_LIST_TOOL,
    MAIL_READ_TOOL, MAIL_SEARCH_TOOL, MAIL_TOOL_NAMES,
};
pub use room_resources::{
    confine as confine_room_resource_path, AdmittedRoomResources, ConfineRefusal, ResolvedResource,
    RoomResourceAdmission, RoomResourceAuditFact, RoomResourceAuthority, RoomResourceCatalogEntry,
    RoomResourceError, RoomResourceOp, RoomResourceScope, ROOM_LIST_TOOL, ROOM_READ_TOOL,
};
mod rooms;
pub use rooms::{RoomRecord, RoomRegistry, RoomStoreError};

/// How long to wait for a single MCP server to connect + list its tools at
/// startup. A server that exceeds this contributes no tools (non-fatal) rather
/// than wedging daemon startup.
const MCP_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// An observed refusal is evidence about fallback eligibility, never a probe.
/// Explicit primary attempts can re-prove service before this bound expires.
const PROVIDER_REFUSAL_TTL: std::time::Duration = std::time::Duration::from_secs(300);

fn readiness_observer(
    config_dir: &Path,
    provider: ProviderId,
) -> ocean_protocol::ReadinessObserver {
    let store = RefusalStore::in_config_dir(config_dir);
    ocean_protocol::ReadinessObserver::new(move |credential, model, observation| {
        let credential = SecretString::new(credential).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "empty provider credential",
            )
        })?;
        let account = account_key(&provider, Some(&credential));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let (scope, refusal) = match observation {
            Some(observation) => {
                let reason = match observation.reason {
                    ocean_protocol::ReadinessReason::Unauthenticated => {
                        UnreadyReason::Unauthenticated
                    }
                    ocean_protocol::ReadinessReason::NoBalance => UnreadyReason::NoBalance,
                    ocean_protocol::ReadinessReason::NoSubscription => {
                        UnreadyReason::NoSubscription
                    }
                    ocean_protocol::ReadinessReason::QuotaExhausted => {
                        UnreadyReason::QuotaExhausted
                    }
                    ocean_protocol::ReadinessReason::RateLimited => UnreadyReason::RateLimited,
                };
                (
                    observation.model_scoped.then_some(model),
                    Some(RefusalObservation {
                        reason,
                        ready_again_at: observation.ready_again_at,
                    }),
                )
            }
            None => (Some(model), None),
        };
        store
            .record(&account, scope, refusal, now)
            .map_err(std::io::Error::other)
    })
}

#[derive(Debug, Default)]
struct ProviderRefusalQuarantine {
    // Closed provider identifiers bound the map; no credential contents.
    rejected_at: std::sync::Mutex<HashMap<&'static str, Instant>>,
}

impl ProviderRefusalQuarantine {
    fn note_auth_rejected(&self, provider: &ProviderId, now: Instant) {
        self.lock().insert(provider.as_str(), now);
    }

    fn clear(&self, provider: &ProviderId) {
        self.lock().remove(provider.as_str());
    }

    fn is_quarantined(&self, provider: &ProviderId, now: Instant) -> bool {
        self.lock()
            .get(provider.as_str())
            .is_some_and(|at| now.saturating_duration_since(*at) < PROVIDER_REFUSAL_TTL)
    }

    fn fallback_candidates(
        &self,
        env: &ProviderEnv,
        failed: &ProviderConfig,
        now: Instant,
        fallback: Option<&agentdir::ModelFallback>,
    ) -> Vec<ProviderConfig> {
        ocean_providers::turn_fallback_candidates(env, failed, |selection| {
            fallback.is_none_or(|policy| policy.allows(selection))
        })
        .into_iter()
        .filter(|config| !self.is_quarantined(&config.selection.provider, now))
        .collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<&'static str, Instant>> {
        self.rejected_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Default page size for a collection list (sessions, projects) when a caller
/// does not specify a limit (OCEAN-250). The list endpoints used to return every
/// row — a daemon with thousands of historical sessions answered a multi-MB JSON
/// blob on every poll. This caps the default; callers page through with the
/// returned cursor. Mirrors `ocean_store::DEFAULT_LIST_LIMIT`.
pub const DEFAULT_LIST_LIMIT: usize = 100;

/// Hard ceiling on a single collection-list page (OCEAN-250). A caller-supplied
/// limit is clamped to this so no list request can be coerced into an unbounded
/// load + serialize. Mirrors `ocean_store::MAX_LIST_LIMIT`.
pub const MAX_LIST_LIMIT: usize = 1000;

/// Default and maximum result counts for transcript history search.
pub const DEFAULT_HISTORY_SEARCH_LIMIT: usize = 20;
pub const MAX_HISTORY_SEARCH_LIMIT: usize = 50;
/// Bound request work before any transcript text is read.
pub const MAX_HISTORY_SEARCH_QUERY_CHARS: usize = 512;

/// Persisted session-model configuration used by daemon selection and config
/// projection. `config_revision > 0` proves at least one explicit config RPC
/// mutation; revision zero covers both inherited new sessions and legacy files.
/// Default `client_type` stamped on newly created sessions when the caller
/// omits `client_type` (one-shot runs and headless API turns). Its row in
/// `ocean_core::clients` keeps prompts and tool policy identical to an omitted
/// client type.
pub const HEADLESS_CLIENT_TYPE: &str = "headless";

/// Normalize an optional `client_type` for a newly created session, falling
/// back to [`HEADLESS_CLIENT_TYPE`] when absent or blank.
pub fn resolve_new_session_client_type(client_type: Option<String>) -> String {
    match client_type {
        Some(value) if !value.trim().is_empty() => value,
        _ => HEADLESS_CLIENT_TYPE.to_string(),
    }
}

/// Settle both names of a turn from `sender`: save the one its chat has from now
/// on and return the client the turn runs as. New sessions that omit
/// `client_type` are tagged `"headless"` so `None` stays reserved for legacy
/// session files.
fn settle_client(
    session: &mut session::Session,
    created_new: bool,
    sender: Option<&str>,
) -> Option<String> {
    if created_new {
        session.client_type = Some(resolve_new_session_client_type(sender.map(str::to_owned)));
        return sender.map(str::to_owned);
    }
    // A Room that posts in a person's chat leaves the name, so mark it here.
    session.room_session |= sender == Some(TURN_ORIGIN_ROOM);
    let chat = session.client_type.take();
    session.client_type = clients::chat_client(chat.as_deref(), sender).map(str::to_owned);
    clients::turn_client(chat.as_deref(), sender).map(str::to_owned)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionModelConfig {
    pub model: String,
    pub provider: String,
    pub config_revision: u64,
    pub client_type: Option<String>,
    /// Persisted display title (`None` when the session is untitled).
    pub title: Option<String>,
    /// Provenance of `title`: `auto` when derived from a turn prompt, `user`
    /// when set explicitly. `None` when the session has no title yet.
    pub title_source: Option<TitleSource>,
    /// The session goal, active or done. `None` when there is none.
    pub goal: Option<SessionGoal>,
}

impl SessionModelConfig {
    fn from_session(session: session::Session) -> Self {
        Self {
            model: session.model,
            provider: session.provider,
            config_revision: session.config_revision,
            client_type: session.client_type,
            title: session.title,
            title_source: session.title_source,
            goal: session.goal,
        }
    }

    /// Resolve explicit pin authority. A positive config revision proves an
    /// explicit mutation even when the selected model equals the global model.
    /// Revision-zero records preserve the legacy model-difference fallback.
    pub fn is_session_pinned(&self, global_model: &str) -> bool {
        self.config_revision > 0 || (!self.model.trim().is_empty() && self.model != global_model)
    }

    /// Preserve a catalog pin's auth route when reconstructing turn selection.
    /// Non-catalog legacy/custom models retain their existing bare-id behavior.
    pub fn model_spec(&self) -> String {
        let route = format!("{}/{}", self.provider, self.model);
        if ocean_providers::catalog_model(&route).is_some() {
            route
        } else {
            self.model.clone()
        }
    }
}

/// Classification of a deterministic transcript-text match, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryMatchKind {
    Exact,
    Lexical,
    Fuzzy,
}

/// One display-transcript match returned by daemon-owned history search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistorySearchHit {
    pub hit_id: String,
    pub session_id: SessionId,
    pub session_title: String,
    pub role: String,
    pub excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_ms: Option<i64>,
    /// Always serialized (`null` for unbound legacy sessions) so Recall clients
    /// receive one stable hit shape.
    #[serde(default)]
    pub workspace_root: Option<String>,
    pub score: f64,
    pub match_kind: HistoryMatchKind,
}

/// Clamp a caller-supplied collection-list limit into the allowed range. `None`
/// ⇒ [`DEFAULT_LIST_LIMIT`]; any value is capped at [`MAX_LIST_LIMIT`] and
/// floored at 1 so `0` can never request an empty-yet-`has_more` page.
pub fn clamp_list_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT)
}

/// One bounded page of a collection list (OCEAN-250).
///
/// `items` holds at most the effective limit of rows, in the list's existing
/// stable order. `next_cursor` is the opaque cursor a client replays to fetch the
/// next page (here, the `id` of the last returned item); it is `Some(..)` when
/// more rows exist and `None` at the end. `has_more` is the same signal as a
/// bool. The list-endpoint analogue of `ocean_store::TranscriptPage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    /// This page's items, in list order, at most the effective limit.
    pub items: Vec<T>,
    /// Cursor for the next page, or `None` at the end of the list.
    pub next_cursor: Option<String>,
    /// Whether at least one more item exists beyond this page.
    pub has_more: bool,
}

/// Order projects newest-first by `(updated_ms DESC, id DESC)` (OCEAN-250).
///
/// The on-disk project index has no inherent order; a stable sort here gives the
/// list endpoint a deterministic sequence so its keyset cursor is meaningful (and
/// matches how sessions are ordered). The `id` tiebreak keeps the order total
/// when two projects share an `updated_ms`.
fn sort_projects_newest_first(projects: &mut [Project]) {
    projects.sort_by(|a, b| {
        b.updated_ms
            .cmp(&a.updated_ms)
            .then_with(|| b.id.cmp(&a.id))
    });
}

/// Page an already-ordered list by an opaque per-item cursor key (OCEAN-250).
///
/// `items` MUST already be in the caller's stable display order (these lists are
/// fully sorted before paging). `key_of` extracts each item's cursor string (a
/// stable, unique id). When `after` is `Some`, we resume *just past* the item
/// whose key equals it; a cursor that matches nothing (item deleted since it was
/// handed out) falls back to the start rather than erroring, so paging is
/// resilient to a stale cursor. At most `clamp_list_limit(limit)` items are
/// returned, with `next_cursor` = the last returned item's key when more remain.
///
/// This is the in-memory counterpart to the store's SQL `LIMIT + 1` sentinel:
/// the file-backed session/project stores load their (already bounded by the
/// filesystem) set and slice it here, so a single response is still capped.
pub fn paginate_by_id<T>(
    items: Vec<T>,
    after: Option<&str>,
    limit: Option<usize>,
    key_of: impl Fn(&T) -> String,
) -> Page<T> {
    let effective_limit = clamp_list_limit(limit);
    // Resume index: the first item *after* the cursor. Unknown cursor ⇒ 0 (start).
    let start = match after {
        Some(cursor) => items
            .iter()
            .position(|it| key_of(it) == cursor)
            .map(|i| i + 1)
            .unwrap_or(0),
        None => 0,
    };
    let remaining = items.len().saturating_sub(start);
    let take = effective_limit.min(remaining);
    let has_more = remaining > take;
    let page: Vec<T> = items.into_iter().skip(start).take(take).collect();
    let next_cursor = if has_more {
        page.last().map(&key_of)
    } else {
        None
    };
    Page {
        items: page,
        next_cursor,
        has_more,
    }
}

/// Build the first user `Message` of a turn from the prompt text and any
/// attached images (OCEAN-115). The content is always `[Text, Image, Image…]`:
/// the text leads, then one `Content::Image` block per image, so the provider
/// encoders (OCEAN-99) serialize vision input alongside the instruction.
///
/// `images.is_none()`/empty reduces to the plain text path — identical to the
/// previous `Message::user_text` behaviour, keeping non-vision turns unchanged.
///
/// Each image's `data` accepts either a bare base64 string or a
/// `data:<mime>;base64,<body>` URL; the prefix is stripped so `Content::Image`
/// holds only the base64 body it expects.
/// Compose the surface-switch notice (Fix 3, TASK-65) prepended to a user turn
/// when the flag of the session's steering surface changed since the last turn.
/// It is emitted AHEAD of the per-turn `[FLAG]` so the model leads with an
/// explicit adjust-your-rendering cue. `flag`/`from` are the
/// [`clients::Client::flag`]s of the new and previous surfaces.
///
/// Single source of truth for the notice text. The rigid lead-in
/// `[surface switch: the user is now messaging you via [` is the exact anchor the
/// DISPLAY strip (`strip_surface_switch_notice` in `session/mod.rs`) peels off
/// transcript projections, and the trailing `]\n` is that strip's terminator —
/// the notice is a single line, so its only `]\n` is the terminator. Kept in sync
/// with the stripper's literals by `surface_switch_notice_anchors_display_strip_marker`;
/// rewording the notice fails that guard rather than silently leaking the preamble.
fn compose_surface_switch_notice(flag: &str, from: &str) -> String {
    format!(
        "[surface switch: the user is now messaging you via [{flag}] (was [{from}]). \
         Adjust your rendering and tone to this surface.]\n"
    )
}

fn build_user_message(text: String, images: Option<&[PromptImage]>) -> Message {
    let mut content = vec![Content::text(text)];
    if let Some(images) = images {
        for img in images {
            let data = strip_data_url_prefix(&img.data).to_string();
            content.push(Content::Image {
                data,
                mime_type: img.mime_type.clone(),
            });
        }
    }
    Message::User {
        content,
        timestamp: ocean_protocol::now_ms(),
    }
}

/// If `s` is a `data:<mime>;base64,<body>` URL, return just `<body>`; otherwise
/// return `s` unchanged. `Content::Image.data` is the raw base64 body.
fn strip_data_url_prefix(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix("data:") {
        if let Some(idx) = rest.find("base64,") {
            return &rest[idx + "base64,".len()..];
        }
    }
    s
}

/// Subdirectory under the config dir where plugin packs live, each as its own
/// directory containing a `plugin.toml`. Overridable via `OCEAN_PLUGINS_DIR`
/// (mirrors how MCP servers are config-driven and how the config dir itself is
/// env-overridable).
const PLUGINS_DIRNAME: &str = "plugins";

/// Inner runtime state that's swappable at runtime (model, provider, key).
/// Kept behind an `Arc<RwLock<_>>` so a single AgentRuntime instance can
/// re-bind to a different model without restarting the daemon process.
#[derive(Debug, Clone)]
struct RuntimeState {
    model: Model,
    hub_upstream_api: Option<String>,
    api_key: Option<String>,
    backend_name: String,
    provider_config: ProviderConfig,
}

impl RuntimeState {
    async fn refresh_local_context(&mut self, env: &ProviderEnv) {
        let selection = &mut self.provider_config.selection;
        let override_window = ocean_providers::configured_local_context_window(
            env,
            selection.provider.as_str(),
            &selection.model,
            selection.max_output_tokens,
        );
        let override_vision = ocean_providers::configured_local_vision(
            env,
            selection.provider.as_str(),
            &selection.model,
        );
        let serving = if override_window.is_some() && override_vision.is_some() {
            Default::default()
        } else {
            ocean_protocol::local_context::backend_serving(&self.model, override_window.is_some())
                .await
        };
        if let Some(vision) = override_vision {
            self.model.supports_images = vision;
        } else if serving.vision == Some(true) {
            self.model.supports_images = true;
        }
        let window = override_window.or(serving.context_window);
        if let Some(window) = window.filter(|window| *window >= 2) {
            if window <= self.model.max_tokens {
                self.model.max_tokens = window / 2;
                selection.max_output_tokens = self.model.max_tokens;
            }
            selection.context_window = window;
            self.model.context_window = window;
        }
    }
}

/// Native Ocean agent runtime.
///
/// Daemon-owned wrapper around `ocean-runtime` that adds Ocean's session,
/// history, config, and permission layers on top of the underlying agent loop.
/// Opaque ownership of one session's mutation lane. The guard is deliberately
/// not exposed so callers cannot unlock early or operate on another id.
pub struct SessionOperationLease {
    id: SessionId,
    _guard: tokio::sync::OwnedMutexGuard<()>,
    admitted_request: std::sync::Mutex<Option<RequestId>>,
    /// The turn that ended under this lease. Fields are dropped in this order,
    /// so its hooks run after the lane is free.
    ended: std::sync::Mutex<Option<turn_hooks::Ended>>,
}

#[derive(Debug)]
struct SteeringTurn {
    turn_id: RequestId,
    inbox: Arc<ocean_runtime::SteeringInbox>,
}

type SteeringRegistry = Arc<std::sync::Mutex<HashMap<SessionId, SteeringTurn>>>;

/// A running turn's claim on its session's steering inbox. Hand
/// [`SteeringRegistration::inbox`] to the turn's [`PromptControl`]; dropping
/// the registration (turn finished, failed or panicked) closes the inbox and
/// unregisters it, so later steers are refused rather than accepted into a
/// mailbox nothing will read.
#[derive(Debug)]
pub struct SteeringRegistration {
    registry: SteeringRegistry,
    session_id: SessionId,
    inbox: Arc<ocean_runtime::SteeringInbox>,
}

impl SteeringRegistration {
    pub fn inbox(&self) -> Arc<ocean_runtime::SteeringInbox> {
        Arc::clone(&self.inbox)
    }
}

impl Drop for SteeringRegistration {
    fn drop(&mut self) {
        let undelivered = self.inbox.close();
        if !undelivered.is_empty() {
            tracing::info!(
                session_id = %self.session_id,
                count = undelivered.len(),
                "turn ended with steering messages undelivered"
            );
        }
        let mut registry = self.registry.lock().unwrap_or_else(|p| p.into_inner());
        // Only remove our own entry: a newer turn on the same session may
        // already have registered its inbox.
        if registry
            .get(&self.session_id)
            .is_some_and(|current| Arc::ptr_eq(&current.inbox, &self.inbox))
        {
            registry.remove(&self.session_id);
        }
    }
}

impl SessionOperationLease {
    fn new(id: SessionId, guard: tokio::sync::OwnedMutexGuard<()>) -> Self {
        Self {
            id,
            _guard: guard,
            admitted_request: Default::default(),
            ended: Default::default(),
        }
    }

    pub fn session_id(&self) -> SessionId {
        self.id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionOperationBusy;

impl std::fmt::Display for SessionOperationBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("session has an active operation")
    }
}

impl std::error::Error for SessionOperationBusy {}

/// Enroll each launch before handing it to code that can await or be cancelled.
#[derive(Debug, Default)]
struct OwnedPlugins {
    inner: std::sync::Mutex<OwnedPluginsState>,
}

#[derive(Debug, Default)]
struct OwnedPluginsState {
    closed: bool,
    processes: Vec<ocean_plugin::PluginProcess>,
}

impl OwnedPlugins {
    fn launch(
        &self,
        spawn: impl FnOnce() -> Result<ocean_plugin::SubprocessPlugin, ocean_plugin::PluginError>,
    ) -> Result<Arc<ocean_plugin::SubprocessPlugin>, ocean_plugin::PluginError> {
        let mut state = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        if state.closed {
            return Err(ocean_plugin::PluginError::Transport(
                "subprocess plugin launches are closed".into(),
            ));
        }
        state
            .processes
            .retain(|process| process.exit_receipt().is_none());
        let plugin = spawn()?;
        state
            .processes
            .push(plugin.process().expect("spawned subprocess").clone());
        Ok(Arc::new(plugin))
    }

    async fn shutdown(&self) -> std::io::Result<()> {
        let processes = {
            let mut state = self.inner.lock().unwrap_or_else(|err| err.into_inner());
            state.closed = true;
            state.processes.clone()
        };
        // Start all releases together so the EOF grace is shared across children.
        let results =
            futures::future::join_all(processes.iter().map(|process| process.release())).await;
        let mut state = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        state
            .processes
            .retain(|process| process.exit_receipt().is_none());
        results
            .into_iter()
            .try_for_each(|receipt| receipt.map(|_| ()))
    }
}

#[derive(Debug, Clone)]
pub struct AgentRuntime {
    config_dir: PathBuf,
    /// Answers for the whole session store without reading every file.
    session_index: Arc<session::SessionIndex>,
    state: Arc<RwLock<RuntimeState>>,
    /// Source of tools for every turn. Built-ins plus any MCP/skill providers,
    /// flattened per turn through `tools_for_session`. The agent loop never
    /// builds tools directly — this is the one seam that replaced the old
    /// hardcoded `default_tools()` call. Assembled once at startup.
    capabilities: Arc<CapabilityRegistry>,
    owned_plugins: Arc<OwnedPlugins>,
    /// Owner of every session's browser (see [`Self::browser`]). `None` until
    /// capabilities are assembled.
    browser: Option<Arc<ocean_runtime::tools::browser::BrowserProvider>>,
    /// The same memory-store authority backing the registry's ordinary
    /// operator provider. It alone can mint opaque Room handles from final
    /// admission evidence, so room tools can never be redirected by a raw key.
    memory_factory: Option<memory_tools::MemoryToolsFactory>,
    startup_native_mcp: std::collections::HashSet<String>,
    /// Per-session turn serialization. A turn against a session must hold this
    /// session's lock across load → run → save, so two concurrent turns on the
    /// same session can't both load the same history and clobber each other's
    /// transcript (lost-update corruption). Keyed by SessionId; entries are
    /// created on demand and kept for the process lifetime (one cheap Arc<Mutex>
    /// per session ever touched — negligible).
    session_locks: Arc<std::sync::Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>>,
    /// Open mid-turn steering inboxes, one per session whose operator turn is
    /// running (see [`AgentRuntime::open_steering`]). Entries live exactly as
    /// long as the turn's [`SteeringRegistration`].
    steering: SteeringRegistry,
    /// `<config_dir>/ocean.toml` as it was when the runtime was built.
    ///
    /// Its `[[hooks.Stop]]` are the plugin-agnostic wake/engagement seam: at
    /// turn end the runtime fires the configured `Stop` hook subprocesses (ocean-hooks contract —
    /// `{cwd, session_id, stop_hook_active}` on stdin, optional
    /// `{"decision":"block","reason":…}` on stdout) and a blocking decision
    /// continues the turn with `reason` as the next user message. Ocean core
    /// knows nothing about any specific consumer (stitchpad, notifiers, audit
    /// loggers); those live entirely in operator config. Empty config → zero
    /// cost, zero behavior change.
    settings: Arc<Settings>,
    turn_hooks: TurnHooks,
    /// Observed credential refusals affect fallback selection only, shared by
    /// this runtime's clones but isolated from independently constructed runtimes.
    provider_quarantine: Arc<ProviderRefusalQuarantine>,
    /// Test-only override for the per-turn environment snapshot used by provider
    /// failover (OCEAN-275). Production always reads the real process env via
    /// [`AgentRuntime::turn_env`]; tests inject a deterministic [`ProviderEnv`]
    /// here so the failover policy can be exercised end-to-end through `prompt`
    /// without mutating (and racing on) the global process environment.
    #[cfg(test)]
    test_env: Option<ProviderEnv>,
    /// Test-only scripted provider for [`AgentRuntime::compact_session`]'s
    /// one-shot summarize call, mirroring the `test_env` idiom: production
    /// always dispatches through `ocean_protocol::stream_simple`.
    #[cfg(test)]
    test_compact_provider: Option<TestCompactProvider>,
    /// Test-only scripted provider for ordinary turns, so a turn that completes
    /// some rounds and then fails can be driven through `prompt`.
    #[cfg(any(test, feature = "test-observe"))]
    test_turn_provider: Option<TestCompactProvider>,
    /// Injected after the accepted-user checkpoint, before any provider/tool work.
    #[cfg(test)]
    test_dispatch_status: HashMap<&'static str, u16>,
    #[cfg(test)]
    test_dispatch_attempts: Arc<std::sync::Mutex<Vec<&'static str>>>,
    /// Deterministic refusal TTL boundary without sleeping or global clock state.
    #[cfg(test)]
    test_provider_now: Option<Instant>,
}

/// Debug-opaque wrapper so the `dyn Provider` test seam doesn't break
/// `AgentRuntime`'s `#[derive(Debug)]`.
#[cfg(any(test, feature = "test-observe"))]
#[derive(Clone)]
struct TestCompactProvider(Arc<dyn ocean_protocol::Provider>);

#[cfg(any(test, feature = "test-observe"))]
impl std::fmt::Debug for TestCompactProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TestCompactProvider")
    }
}

impl AgentRuntime {
    /// Build the runtime from the environment with **built-in tools only**.
    ///
    /// MCP/extension providers are connected separately via
    /// [`with_extensions`](Self::with_extensions), which is async (it spawns and
    /// handshakes child processes). Keeping `from_env` sync and built-ins-only
    /// preserves every existing caller and test; the daemon upgrades the
    /// registry with `.with_extensions().await` right after construction.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::with_config_dir(config_dir_from_env())
    }

    /// Test-only: script the provider behind real-loop turns, so dependent
    /// crates' tests can observe what a turn sends it.
    #[cfg(any(test, feature = "test-observe"))]
    pub fn set_test_turn_provider(&mut self, provider: Arc<dyn ocean_protocol::Provider>) {
        self.test_turn_provider = Some(TestCompactProvider(provider));
    }

    /// Build the runtime rooted at an explicit config dir instead of the
    /// process-global `OCEAN_CONFIG_DIR`.
    ///
    /// The config dir owns the on-disk project/session store, so injecting it
    /// lets embedders — and parallel tests — each own an isolated store without
    /// racing on shared process env (two runtimes reading a clobbered
    /// `OCEAN_CONFIG_DIR` otherwise collide on the same `projects.json`,
    /// producing atomic-rename races and cross-test 404s). Model and credential
    /// resolution still read the process env via `build_state_from_env`; only
    /// the on-disk root is injected. `from_env` is the production default and
    /// simply resolves the dir from the environment first.
    pub fn with_config_dir(config_dir: PathBuf) -> anyhow::Result<Self> {
        let settings = Settings::load(&config_dir);
        Self::with_settings(config_dir, settings)
    }

    /// [`with_config_dir`](Self::with_config_dir), with settings the caller has
    /// already read.
    pub fn with_settings(config_dir: PathBuf, settings: Settings) -> anyhow::Result<Self> {
        let state = build_state_from_env(&config_dir)?;
        let runtime = Self {
            config_dir: config_dir.clone(),
            session_index: Arc::new(session::SessionIndex::new(&config_dir)),
            state: Arc::new(RwLock::new(state)),
            capabilities: Arc::new(CapabilityRegistry::new(vec![Arc::new(builtin_provider(
                &config_dir,
            ))])),
            owned_plugins: Arc::new(OwnedPlugins::default()),
            browser: None,
            memory_factory: None,
            startup_native_mcp: Default::default(),
            session_locks: Arc::new(std::sync::Mutex::new(HashMap::new())),
            steering: SteeringRegistry::default(),
            turn_hooks: TurnHooks::new(config_dir, &settings),
            settings: Arc::new(settings),
            provider_quarantine: Arc::new(ProviderRefusalQuarantine::default()),
            #[cfg(test)]
            test_env: None,
            #[cfg(test)]
            test_compact_provider: None,
            #[cfg(any(test, feature = "test-observe"))]
            test_turn_provider: None,
            #[cfg(test)]
            test_dispatch_status: HashMap::new(),
            #[cfg(test)]
            test_dispatch_attempts: Arc::new(std::sync::Mutex::new(Vec::new())),
            #[cfg(test)]
            test_provider_now: None,
        };
        runtime.migrate_legacy_sessions();
        // Bound on-disk session growth: prune session files past the TTL once
        // at startup, off the hot turn path (OCEAN-209).
        runtime.session_file_gc();
        Ok(runtime)
    }

    /// The daemon-owned configuration root captured when this runtime was built.
    /// Read-only adapters use this instead of re-reading process-global
    /// environment variables, keeping one coherent authority in parallel tests
    /// and for the lifetime of the daemon.
    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// What `ocean.toml` asked for when the runtime was built, and what of it
    /// is not in effect.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Issue one opaque Room-memory handle from authoritative admission
    /// evidence. A missing/unavailable memory factory is a fail-closed error;
    /// callers must never downgrade the Room to operator or disabled memory.
    pub fn admit_room_memory(
        &self,
        admission: &impl RoomMemoryAdmission,
    ) -> anyhow::Result<AdmittedRoomMemory> {
        self.memory_factory
            .as_ref()
            .context("memory provider unavailable")?
            .admit_room(admission)
    }

    /// Mint one opaque Room-history handle from final admission evidence and
    /// the daemon-owned durable history source. The source receives the fixed
    /// Room/agent/generation scope on every retrieval; model arguments cannot
    /// replace any part of it.
    pub fn admit_room_history(
        &self,
        admission: &impl RoomHistoryAdmission,
        source: Arc<dyn RoomHistorySource>,
    ) -> anyhow::Result<AdmittedRoomHistory> {
        AdmittedRoomHistory::from_admission(admission, source)
    }

    /// Mint a handle for room voice and grant-only tools from the same final
    /// admission. Concrete tools must enforce that
    /// admission on every operation.
    pub fn admit_room_turn_tools(
        &self,
        admission: &impl RoomHistoryAdmission,
        tools: Vec<SharedTool>,
    ) -> anyhow::Result<AdmittedRoomTurnTools> {
        AdmittedRoomTurnTools::from_admission(admission, tools)
    }

    /// Mint one opaque read-only mailbox handle (issue #553) from final
    /// admission evidence and the daemon-owned provider backend. The backend
    /// receives the fixed Room/agent/generation scope on every read and must
    /// re-check current admission itself; model arguments cannot replace any
    /// part of it, and no write, send, or delete operation exists on the handle.
    pub fn admit_room_mail(
        &self,
        admission: &impl RoomMailAdmission,
        source: Arc<dyn RoomMailSource>,
    ) -> anyhow::Result<AdmittedRoomMail> {
        AdmittedRoomMail::from_admission(admission, source)
    }

    /// Mint one opaque contributed-folder handle (Rooms Phase 2d) from final
    /// admission evidence, the daemon-owned resource authority, and the
    /// catalog of grants that admit this agent. The authority re-validates
    /// both generations on every call; the catalog is display only.
    pub fn admit_room_resources(
        &self,
        admission: &impl RoomResourceAdmission,
        authority: Arc<dyn RoomResourceAuthority>,
        catalog: Vec<RoomResourceCatalogEntry>,
    ) -> anyhow::Result<AdmittedRoomResources> {
        AdmittedRoomResources::from_admission(admission, authority, catalog)
    }

    /// Connect configured MCP servers and fold their tools into the capability
    /// registry, on top of the built-ins. Without any configured in
    /// `ocean.toml` the registry stays built-ins-only. Each server is
    /// connected with a timeout and non-fatally — a server that fails to start
    /// logs a warning and contributes no tools, never blocking startup.
    ///
    /// Consuming builder so the daemon can do
    /// `AgentRuntime::from_env()?.with_extensions(longhouse).await` before sharing
    /// the runtime behind an `Arc`.
    ///
    /// `longhouse` is the daemon's shared read-side topic registry. Passing the
    /// SAME `Arc` the HTTP routes serve off means a council convened via the
    /// `longhouse__convene` tool, and the topics an agent reads via
    /// `longhouse__board_read`, share one observable board with the operator
    /// surface. `None` (tests / embedders without a daemon) simply omits the
    /// Longhouse provider.
    pub async fn with_extensions(
        mut self,
        longhouse: Option<ocean_longhouse::LonghouseRegistryHandle>,
    ) -> Self {
        let built = build_capability_registry(
            &self.config_dir,
            &self.settings.config,
            longhouse,
            &self.owned_plugins,
        )
        .await;
        self.capabilities = Arc::new(built.registry);
        self.browser = built.browser;
        self.memory_factory = built.memory_factory;
        self.startup_native_mcp = built.startup_native_mcp;
        self
    }

    /// The provider that owns every session's browser, once
    /// [`Self::with_extensions`] has assembled capabilities.
    pub fn browser(&self) -> Option<Arc<ocean_runtime::tools::browser::BrowserProvider>> {
        self.browser.clone()
    }

    /// Close one session's browser and free its slot. False when the session
    /// had none (or the browser is shared, which no session owns).
    pub async fn close_browser_session(&self, session_id: &str) -> bool {
        match &self.browser {
            Some(browser) => browser.close_session(session_id).await,
            None => false,
        }
    }

    /// Close every browser idle longer than [`Self::browser_idle_secs`];
    /// returns how many were closed.
    pub async fn reap_idle_browsers(&self) -> usize {
        match &self.browser {
            Some(browser) => browser.reap_idle().await,
            None => 0,
        }
    }

    /// The live private profile directory of `session_id`'s browser.
    pub async fn browser_session_profile_dir(&self, session_id: &str) -> Option<PathBuf> {
        self.browser.as_ref()?.session_profile_dir(session_id).await
    }

    /// The most recently used session with a live browser, as
    /// `(session_id, profile_dir)`.
    pub async fn active_browser_session(&self) -> Option<(String, PathBuf)> {
        self.browser.as_ref()?.active_session().await
    }

    /// `[browser] idle_secs` from ocean.toml (default 900): how long a session's
    /// browser may sit unused before the daemon's reaper closes it.
    pub fn browser_idle_secs(&self) -> u64 {
        let browser = self.settings.config.browser.as_ref();
        browser.map_or_else(
            || config::BrowserSection::default().idle_secs,
            |browser| browser.idle_secs,
        )
    }

    /// Close every per-session browser and give every pool lease back. Called
    /// on daemon shutdown so no Chrome process, temp profile or leased computer
    /// outlives the daemon. Bounded: after eight seconds it gives up (dropping
    /// the provider still kills local Chrome, and the pool expires leases it
    /// did not hear about), so a dead pool cannot hold up process exit.
    pub async fn shutdown_browsers(&self) {
        if let Some(browser) = &self.browser {
            let bounded =
                tokio::time::timeout(std::time::Duration::from_secs(8), browser.shutdown_all());
            if bounded.await.is_err() {
                tracing::warn!("browser shutdown timed out; leaving cleanup to process exit");
            }
        }
    }

    /// Fence subprocess launches and wait for each owned child to exit.
    pub async fn shutdown_plugins(&self) -> std::io::Result<()> {
        self.owned_plugins.shutdown().await
    }

    /// Get (or create) the per-session turn lock for `id`.
    ///
    /// Two robustness properties (OCEAN-182):
    ///
    /// 1. **Poison recovery.** A panic inside the guarded section (load → run →
    ///    save) poisons the std `Mutex` wrapping the registry. We recover via
    ///    `into_inner()` — matching the daemon's event-bus idiom — instead of
    ///    `.expect()`, so a single panicked turn can't permanently wedge every
    ///    future turn on every session.
    ///
    /// 2. **Stale-entry pruning.** The HashMap held one `Arc<Mutex<()>>` per
    ///    session ever touched, never removed → unbounded growth on a
    ///    long-lived daemon. We opportunistically `retain` only entries that
    ///    still have an active holder before handing out the requested lock.
    ///
    ///    Strong-count reasoning: an in-flight turn holds a CLONE of the Arc, so
    ///    a live entry has `strong_count >= 2` (one in the map + one per active
    ///    turn). An entry no turn holds has `strong_count == 1` (only the map).
    ///    `retain(|_, l| Arc::strong_count(l) > 1)` therefore drops exactly the
    ///    idle entries. Crucially this runs BEFORE we `entry(id).or_insert` the
    ///    requested id: the lock we're about to hand out is either not yet in
    ///    the map (fresh insert after retain) or is an existing live entry the
    ///    caller already holds — never an idle entry that retain would prune.
    ///    The clone we return then bumps the requested id's count to >= 2 before
    ///    the registry lock is released, so a concurrent `session_lock` call
    ///    can't prune it out from under us either.
    fn session_lock(&self, id: SessionId) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.session_locks.lock().unwrap_or_else(|p| p.into_inner());
        // Drop entries no active turn holds. Safe to run before inserting `id`:
        // it only ever touches OTHER entries (an existing `id` entry is, by
        // definition, currently held by this caller's in-flight turn and so has
        // strong_count >= 2).
        map.retain(|_, lock| Arc::strong_count(lock) > 1);
        map.entry(id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Acquire the shared mutation lane for a durable queued internal operation.
    pub async fn session_operation(&self, id: SessionId) -> SessionOperationLease {
        SessionOperationLease::new(id, self.session_lock(id).lock_owned().await)
    }

    /// Open a steering inbox for the operator turn about to run on
    /// `session_id`, replacing (and closing) any stale one. Hold the returned
    /// registration for exactly the turn's lifetime.
    pub fn open_steering(&self, session_id: SessionId, turn_id: RequestId) -> SteeringRegistration {
        let inbox = Arc::new(ocean_runtime::SteeringInbox::new());
        let previous = self
            .steering
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                session_id,
                SteeringTurn {
                    turn_id,
                    inbox: Arc::clone(&inbox),
                },
            );
        if let Some(previous) = previous {
            previous.inbox.close();
        }
        SteeringRegistration {
            registry: Arc::clone(&self.steering),
            session_id,
            inbox,
        }
    }

    /// Enqueue on the session's current turn and return the turn that accepted
    /// the message. An expected turn must match that registration. Hold the
    /// registry lock through the inbox push so replacement cannot interleave.
    pub fn steer(
        &self,
        session_id: SessionId,
        expected_turn_id: Option<RequestId>,
        message: ocean_runtime::SteeringMessage,
    ) -> Result<RequestId, ocean_runtime::SteerRefusal> {
        let registry = self.steering.lock().unwrap_or_else(|p| p.into_inner());
        let turn = registry
            .get(&session_id)
            .filter(|turn| expected_turn_id.is_none_or(|expected| expected == turn.turn_id))
            .ok_or(ocean_runtime::SteerRefusal::Closed)?;
        turn.inbox.push(message)?;
        Ok(turn.turn_id)
    }

    /// Try to acquire the shared mutation lane without queueing. Interactive
    /// admission and compaction use this so a busy session returns conflict
    /// before any model call or lifecycle claim.
    pub fn try_session_operation(
        &self,
        id: SessionId,
    ) -> Result<SessionOperationLease, SessionOperationBusy> {
        self.session_lock(id)
            .try_lock_owned()
            .map(|guard| SessionOperationLease::new(id, guard))
            .map_err(|_| SessionOperationBusy)
    }

    /// Test-only view of the live per-session lock registry size, so prune
    /// tests can assert idle entries were evicted.
    #[cfg(test)]
    fn session_lock_count(&self) -> usize {
        self.session_locks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }

    fn snapshot(&self) -> RuntimeState {
        self.state.read().expect("runtime state poisoned").clone()
    }

    /// The global runtime state for a turn, with its credential re-resolved
    /// against `env`.
    ///
    /// `set_model` resolves the provider config once and stores it, so the
    /// stored state carries the credential exactly as it was at selection
    /// time. The turn-top OAuth refresh rewrites auth.json, but nothing
    /// re-read it: a daemon that (re)started on an expired block kept "missing
    /// credential" in its snapshot and routed every turn to a fallback until an
    /// operator re-picked the model, and a token that rotated after selection
    /// kept streaming the old bearer. Re-resolving the SAME selection from the
    /// same env the failover decision uses makes the stored credential live;
    /// the refreshed state is written back so `/ready` and later turns see it
    /// too.
    ///
    /// Credential and hub changes are applied only for the same selection.
    /// A failed resolution or a missing direct credential retains the stored
    /// direct snapshot.
    fn refreshed_global_snapshot(&self, env: &ProviderEnv) -> RuntimeState {
        let stored = self.snapshot();
        let mut probe = env.clone();
        let selection = &stored.provider_config.selection;
        let model_spec =
            if stored.provider_config.hub.is_some() || selection.provider == ProviderId::Xai {
                stored.backend_name.clone()
            } else {
                selection.model.clone()
            };
        probe.vars.insert("OCEAN_MODEL".to_string(), model_spec);
        let fresh = match resolve_provider_config(&probe) {
            Ok(config) if config.selection == stored.provider_config.selection => config,
            _ => return stored,
        };
        if fresh == stored.provider_config
            || (fresh.credential.is_none()
                && fresh.hub.is_none()
                && stored.provider_config.hub.is_none())
        {
            return stored;
        }
        match state_from_provider_config(fresh) {
            Ok(state) => {
                let mut current = self.state.write().expect("runtime state poisoned");
                if current.provider_config == stored.provider_config {
                    *current = state.clone();
                }
                state
            }
            Err(_) => stored,
        }
    }

    /// The per-turn environment snapshot driving provider failover (OCEAN-275).
    ///
    /// Production reads the live process environment. In test builds a runtime
    /// may carry an injected [`ProviderEnv`] (`test_env`) so failover behavior is
    /// deterministic without touching global process env; when unset it falls
    /// back to the process env exactly like production.
    fn turn_env(&self) -> ProviderEnv {
        #[cfg(test)]
        if let Some(env) = &self.test_env {
            return env.clone();
        }
        provider_env_for_config_dir(&self.config_dir)
    }

    fn provider_now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.test_provider_now {
            return now;
        }
        Instant::now()
    }

    pub fn backend_name(&self) -> String {
        self.snapshot().backend_name
    }

    pub fn provider_readiness(&self) -> ProviderReadiness {
        let refusals = RefusalStore::in_config_dir(&self.config_dir).projection();
        let snapshot = self.snapshot();
        let snapshot = if snapshot.provider_config.hub.is_some() {
            self.refreshed_global_snapshot(&self.turn_env())
        } else {
            snapshot
        };
        snapshot.provider_config.readiness_with_refusals(&refusals)
    }

    /// The ordered list of **ready fallback providers** for the current model
    /// (OCEAN-275), as non-secret `provider/model` labels.
    ///
    /// These are the alternates a degraded primary (or a pre-stream
    /// connect-failure) would route to, highest-priority first, drawn from the
    /// same environment a turn would use. Surfaced in `/ready` so an operator can
    /// see at a glance whether failover has anywhere to go — an empty list while
    /// the primary is degraded is the "all providers degraded" condition. Carries
    /// no credentials, only provider/model identifiers.
    /// Observed 401/403 refusals are filtered until expiry or successful service.
    pub fn fallback_providers(&self) -> Vec<String> {
        let env = self.turn_env();
        let primary = self.snapshot().provider_config;
        let primary = if primary.hub.is_some() {
            self.refreshed_global_snapshot(&env).provider_config
        } else {
            primary
        };
        self.provider_quarantine
            .fallback_candidates(&env, &primary, self.provider_now(), None)
            .into_iter()
            .map(|cfg| {
                format!(
                    "{}/{}",
                    cfg.selection.provider.as_str(),
                    cfg.selection.model
                )
            })
            .collect()
    }

    /// Currently-bound model and provider id, for `/model` read paths.
    pub fn current_model(&self) -> (String, String) {
        let s = self.snapshot();
        (
            s.provider_config.selection.provider.as_str().to_string(),
            s.provider_config.selection.model.clone(),
        )
    }

    /// Swap the active model. Resolves a fresh provider config from the
    /// process environment with `OCEAN_MODEL` overridden, then atomically
    /// replaces the runtime state. Fails (without mutating anything) if
    /// the new selection doesn't resolve. Antigravity also requires the CLI
    /// to report an active sign-in before the swap.
    pub fn set_model(&self, model_spec: &str) -> anyhow::Result<(String, String)> {
        let mut env = self.turn_env();
        env.vars
            .insert("OCEAN_MODEL".to_string(), model_spec.to_string());
        // If model spec doesn't have a known provider, the env-driven
        // OCEAN_PROVIDER override carries through; we don't force-clear it.
        let provider_config = resolve_provider_config(&env)
            .map_err(|e| anyhow::anyhow!("failed to resolve model `{model_spec}`: {e}"))?;
        if provider_config.selection.provider == ProviderId::Antigravity {
            let readiness = provider_config.readiness();
            if let Some(error) = readiness.error {
                return Err(error.into());
            }
        }
        let state = state_from_provider_config(provider_config)?;
        let label = (
            state
                .provider_config
                .selection
                .provider
                .as_str()
                .to_string(),
            state.provider_config.selection.model.clone(),
        );
        *self.state.write().expect("runtime state poisoned") = state;
        // Remember this choice so the next daemon start resumes on it instead of
        // snapping back to a hardcoded default. Last-used wins.
        persist_last_model(&self.config_dir, &format!("{}/{}", label.0, label.1));
        Ok(label)
    }

    /// Resolve a fresh [`RuntimeState`] for a model alias **without** mutating
    /// the runtime's global state or persisting the choice (OCEAN-36).
    ///
    /// This is the per-turn counterpart to [`set_model`](Self::set_model): it
    /// runs the same provider-config resolution (so credentials, base_url, and
    /// the openai-vs-anthropic provider routing all match), but returns the
    /// state for the caller to use for a single turn. Two concurrent turns can
    /// therefore drive different models without racing through the shared
    /// global selection. Fails (touching nothing) if the alias doesn't resolve
    /// or has no credential.
    fn resolve_state_for_model(&self, model_spec: &str) -> anyhow::Result<RuntimeState> {
        // Same env source the turn's failover decisions use (`turn_env`). This
        // is not a cached per-turn snapshot: outside tests each call is a fresh
        // `ProviderEnv::from_process()` read, exactly as before. Under
        // `cfg(test)` it is the injected hermetic env, so an override whose
        // credential lives there resolves instead of spuriously degrading.
        let mut env = self.turn_env();
        env.vars
            .insert("OCEAN_MODEL".to_string(), model_spec.to_string());
        let provider_config = resolve_provider_config(&env)
            .map_err(|e| anyhow::anyhow!("failed to resolve model `{model_spec}`: {e}"))?;
        state_from_provider_config(provider_config)
    }

    /// Whether the current turn resolver can construct this model's wire route.
    /// This does not mutate selection, contact the provider, or prove readiness
    /// or entitlement. Callers must leave actual turn resolution to `prompt`.
    pub fn model_is_routable(&self, model_spec: &str) -> bool {
        self.resolve_state_for_model(model_spec).is_ok()
    }

    /// One-shot, single-completion call against an arbitrary model alias on a
    /// FRESH context — no session, no history, no tools, no agent loop. Resolves
    /// `model_spec` through the same provider-config machinery as a real turn
    /// ([`resolve_state_for_model`]), makes ONE `stream_simple` call with the
    /// given system + user text, and returns the collected assistant text plus
    /// the resolved model id (for attribution).
    ///
    /// This is the seam the daemon's advisor observer runs on: it deliberately
    /// does not touch the runtime's global state, so an advisor pass is a pure
    /// side call that can never perturb an operator turn. Errors (bad alias,
    /// missing credential, provider failure) are returned to the caller, which
    /// logs and drops them — the advisor is fully best-effort.
    pub async fn complete_once(
        &self,
        model_spec: &str,
        system_prompt: &str,
        user_text: &str,
    ) -> anyhow::Result<(String, String)> {
        use futures::StreamExt as _;

        let state = self.resolve_state_for_model(model_spec)?;
        if state.provider_config.hub.is_some() {
            if let Some(reason) = Self::preflight_error_for(&state) {
                anyhow::bail!("{reason}");
            }
        }
        let model_id = state.model.id.clone();

        let ctx = ocean_protocol::Context {
            system_prompt: Some(system_prompt.to_string()),
            messages: vec![Message::user_text(user_text)],
            tools: Vec::new(),
            dynamic_tool_declarations: Vec::new(),
            tool_choice: ocean_protocol::ToolChoice::Auto,
        };

        let mut options = ocean_protocol::StreamOptions {
            api_key: state.api_key.clone(),
            readiness_provider: Some(state.provider_config.selection.provider.as_str().into()),
            readiness_observer: Some(readiness_observer(
                &self.config_dir,
                state.provider_config.selection.provider.clone(),
            )),
            base_url: Some(state.provider_config.selection.base_url.clone()),
            hub_upstream_api: state.hub_upstream_api.clone(),
            auth: auth_method_for(&state.provider_config),
            ..Default::default()
        };
        if let Some(account_id) = &state.provider_config.account_id {
            options
                .headers
                .insert("chatgpt-account-id".into(), account_id.clone());
        }

        let mut stream = ocean_protocol::stream_simple(&state.model, &ctx, &options).await?;
        let mut text = String::new();
        while let Some(ev) = stream.next().await {
            match ev? {
                ocean_protocol::AssistantMessageEvent::TextDelta { delta, .. } => {
                    text.push_str(&delta);
                }
                ocean_protocol::AssistantMessageEvent::Done { message, .. } => {
                    // Fall back to the finalized message text if no deltas were
                    // observed (some providers emit only a terminal message).
                    if text.is_empty() {
                        for c in &message.content {
                            if let Content::Text { text: t } = c {
                                text.push_str(t);
                            }
                        }
                    }
                    break;
                }
                ocean_protocol::AssistantMessageEvent::Error { error, .. } => {
                    let msg = error
                        .content
                        .iter()
                        .find_map(|c| match c {
                            Content::Text { text } => Some(text.clone()),
                            _ => None,
                        })
                        .unwrap_or_else(|| "provider error".to_string());
                    anyhow::bail!("advisor provider error: {msg}");
                }
                _ => {}
            }
        }
        Ok((text, model_id))
    }

    pub async fn prompt(&self, req: PromptRequest, control: PromptControl) -> PromptResponse {
        let id = req.session_id.unwrap_or_else(SessionId::new_v4);
        let lease = self.session_operation(id).await;
        self.prompt_with_lease(req, control, &lease).await
    }

    /// Execute a turn and save its outcome under a daemon-admitted session
    /// operation lease. The caller retains the lease through terminal lifecycle
    /// publication after this future returns.
    pub async fn prompt_with_lease(
        &self,
        req: PromptRequest,
        control: PromptControl,
        lease: &SessionOperationLease,
    ) -> PromptResponse {
        let mut req = req;
        let request_id = *req.request_id.get_or_insert_with(RequestId::new_v4);
        // Validate lease ownership without touching durable session state.
        let admission = (|| -> anyhow::Result<()> {
            anyhow::ensure!(
                req.session_id.is_none_or(|id| id == lease.id),
                "session operation lease does not match prompt session"
            );
            Ok(())
        })();
        if let Err(error) = admission {
            return PromptResponse {
                ok: false,
                request_id: Some(request_id),
                session_id: req.session_id,
                code: Some(409),
                stop_reason: "invalid_request".into(),
                model_rounds: 0,
                wall_ms: 0,
                stdout: String::new(),
                terminal_error: None,
                stderr: error.to_string(),
                cwd: req.cwd,
                usage: TokenUsage::default(),
                tool_activity: String::new(),
            };
        }
        self.prompt_inner(req, control, lease).await
    }

    async fn prompt_inner(
        &self,
        req: PromptRequest,
        mut control: PromptControl,
        lease: &SessionOperationLease,
    ) -> PromptResponse {
        let request_id = req.request_id.unwrap_or_else(RequestId::new_v4);
        let mut req = req;
        req.request_id = Some(request_id);

        if let Some(reason) = self.settings.refusal() {
            tracing::error!(%reason, "turn refused");
            return PromptResponse {
                request_id: Some(request_id),
                ok: false,
                session_id: req.session_id,
                code: Some(403),
                stop_reason: "policy_hook_broken".into(),
                model_rounds: 0,
                wall_ms: 0,
                stdout: String::new(),
                terminal_error: None,
                stderr: reason,
                cwd: req.cwd,
                usage: TokenUsage::default(),
                tool_activity: String::new(),
            };
        }

        let start = Instant::now();
        // Report the turn/session cwd the daemon resolved from the client request,
        // not the long-lived daemon process cwd. Returning `current_dir()` here
        // made legacy `/v1/prompt` clients look bound to wherever the daemon was
        // launched even when tool/session execution used a different cwd.
        let cwd = req.cwd.clone();

        let provider_unavailable = |error: String| PromptResponse {
            request_id: Some(request_id),
            ok: false,
            session_id: req.session_id,
            code: Some(503),
            stop_reason: "provider_unavailable".into(),
            model_rounds: 0,
            wall_ms: start.elapsed().as_millis() as u64,
            stdout: String::new(),
            terminal_error: control.fallback_policy().map(|_| error.clone()),
            stderr: error,
            cwd: cwd.clone(),
            usage: TokenUsage::default(),
            tool_activity: String::new(),
        };

        // Keep OAuth subscription tokens fresh BEFORE credential resolution
        // reads auth.json — an expired claude-code/codex block used to
        // hard-fail the turn as "missing credential" until the user re-ran the
        // vendor CLI's login. Cheap no-op when everything is fresh;
        // single-flight + per-block cooldown inside; never errors the turn.
        if let Some(auth_file) = self.turn_env().auth_file.clone() {
            oauth_refresh::ensure_fresh(&auth_file).await;
        }

        // Resolve the EFFECTIVE turn state before any readiness/dispatch check
        // (OCEAN-36 + Codex). When the turn pins a per-session `model_id`, the
        // override — not the runtime's global model — must drive the provider
        // preflight, the Fake-vs-real dispatch, and the run itself. Resolving it
        // here (rather than inside `run_prompt`) means a turn pinned to a ready
        // model is no longer rejected because the *global* model is degraded, and
        // an ACP turn pinned to a real model is never silently routed through a
        // global `fake-ok`. A bad alias fails the turn cleanly, without accepting a user message.
        let turn_state = match control.model_id.as_deref() {
            // Explicit per-request model: fail HARD on a bad alias — the operator
            // pinned it, so surface the error rather than silently substituting.
            Some(model_spec) => match self.resolve_state_for_model(model_spec) {
                Ok(state) => Some(state),
                Err(e) => {
                    return PromptResponse {
                        request_id: Some(request_id),
                        ok: false,
                        session_id: req.session_id,
                        code: Some(400),
                        stop_reason: "invalid_request".into(),
                        model_rounds: 0,
                        wall_ms: start.elapsed().as_millis() as u64,
                        stdout: String::new(),
                        terminal_error: None,
                        stderr: e.to_string(),
                        cwd,
                        usage: TokenUsage::default(),
                        tool_activity: String::new(),
                    };
                }
            },
            // An unresolved package model uses the global model only under
            // the legacy, unrestricted policy.
            None => match control.agent_model.as_deref() {
                Some(model_spec) => match self.resolve_state_for_model(model_spec) {
                    Ok(state) => Some(state),
                    Err(e) => {
                        if control.fallback_policy().is_some() {
                            return provider_unavailable(e.to_string());
                        }
                        tracing::warn!(
                            agent_model = %model_spec,
                            error = %e,
                            "agent's declared model did not resolve; using the global model"
                        );
                        None
                    }
                },
                None => None,
            },
        };
        // Resolve the environment ONCE for the whole failover decision (selection
        // + connect-failure), so the fallback list is computed against a single
        // consistent snapshot and the process env is read once per turn.
        let env = self.turn_env();

        // The global model's credential is re-read from `env` here rather than
        // taken from the stored snapshot: `ensure_fresh` above may have just
        // rewritten auth.json, and the snapshot is what the stream would
        // otherwise send (see `refreshed_global_snapshot`).
        let global_snapshot = self.refreshed_global_snapshot(&env);
        let mut turn_snapshot: RuntimeState = turn_state.unwrap_or_else(|| global_snapshot.clone());
        let primary = &turn_snapshot.provider_config.selection;
        if primary.provider == ProviderId::ClaudeCode
            || (!turn_snapshot.provider_config.readiness().ok
                && ocean_providers::has_claude_fallback_matching(&env, primary, |selection| {
                    control.permits_fallback(selection)
                })
                && !self
                    .provider_quarantine
                    .is_quarantined(&ProviderId::ClaudeCode, self.provider_now()))
        {
            oauth_refresh::ensure_native_claude_fresh(env.clone()).await;
            // Re-resolve this exact route, including request/agent overrides.
            if let Ok(fresh) = self.resolve_state_for_model(&turn_snapshot.backend_name) {
                turn_snapshot = fresh;
            }
            self.refreshed_global_snapshot(&env);
        }

        // Selection-time failover (OCEAN-275). If the EFFECTIVE provider for this
        // turn is not ready (degraded / missing credential), route to a ready
        // alternate BEFORE the turn starts — the fully-safe failover point, since
        // nothing has run yet. `resolve_turn_state_with_failover` returns the
        // alternate's state (logging `primary degraded → routed to alternate`), or
        // — when no alternate is ready — a clear "all providers degraded" error
        // rather than the bare single-provider preflight message. A ready primary
        // passes straight through untouched.
        let requested_model = turn_snapshot.provider_config.selection.model.clone();
        let requested_provider = turn_snapshot.provider_config.selection.provider.clone();
        let effective = match Self::resolve_turn_state_with_failover(
            turn_snapshot,
            &env,
            &self.provider_quarantine,
            self.provider_now(),
            &control,
            &cwd,
        ) {
            Ok(state) => state,
            Err(error) => return provider_unavailable(error),
        };
        if let Some(credential) = &effective.provider_config.credential {
            use ocean_providers::CredentialSource;
            let source = match &credential.source {
                CredentialSource::Env { .. } => "env",
                CredentialSource::OceanAuthFile { .. } => "ocean_auth_file",
                CredentialSource::ClaudeCodeCliAuthFile { .. } => "claude_code_cli_auth_file",
                CredentialSource::ClaudeCodeKeychain => "claude_code_keychain",
                CredentialSource::CodexCliAuthFile { .. } => "codex_cli_auth_file",
                CredentialSource::LoginHub => "login_hub",
                CredentialSource::NotRequired => "not_required",
            };
            tracing::info!(
                provider = effective.provider_config.selection.provider.as_str(),
                credential_source = source,
                "selected turn login"
            );
        }
        // Control refusals belong to the resolved route and must precede
        // admission, including a repeated unfinished request identity.
        if let Err(error) = validate_dispatch_control(&effective, &control, &req.cwd) {
            let (code, stop_reason) = prompt_error_status(&error);
            return PromptResponse {
                ok: false,
                request_id: Some(request_id),
                session_id: req.session_id,
                code: Some(code),
                stop_reason: stop_reason.into(),
                model_rounds: 0,
                wall_ms: start.elapsed().as_millis() as u64,
                stdout: String::new(),
                terminal_error: None,
                stderr: error.to_string(),
                cwd,
                usage: TokenUsage::default(),
                tool_activity: String::new(),
            };
        }
        // Existing sessions are admitted only after pure preflight. Fresh
        // sessions acquire their marker at their first transcript checkpoint.
        let admission = (|| -> anyhow::Result<()> {
            if let Some(session) = session::load_resumable(&self.config_dir, lease.id)? {
                // The daemon may compose advisory context after recording the
                // original prompt. Only the lease that recorded it can do so.
                let admitted = *lease.admitted_request.lock().unwrap() == Some(request_id);
                let prompt = session
                    .durable_turn
                    .as_ref()
                    .filter(|turn| admitted && turn.request_id == request_id)
                    .map_or(req.prompt.as_str(), |turn| turn.prompt.as_str())
                    .to_owned();
                self.admit_turn(session, request_id, &prompt)?;
            }
            Ok(())
        })();
        if let Err(error) = admission {
            return PromptResponse {
                ok: false,
                request_id: Some(request_id),
                session_id: req.session_id,
                code: Some(409),
                stop_reason: "invalid_request".into(),
                model_rounds: 0,
                wall_ms: start.elapsed().as_millis() as u64,
                stdout: String::new(),
                terminal_error: None,
                stderr: error.to_string(),
                cwd,
                usage: TokenUsage::default(),
                tool_activity: String::new(),
            };
        }

        // OCEAN-275 honesty: selection-time failover keeps the turn alive, but
        // hiding it from an operator who pinned a model is lying — announce the
        // reroute on the event stream BEFORE any output, and record it on the
        // session so a later `GET /v1/sessions/{id}` shows the requested model.
        // Detection is the (provider, model) ROUTE pair, not the model id
        // alone: a same-model fallback through a DIFFERENT provider (e.g.
        // claude-code/claude-opus-5-5 → anthropic/claude-opus-5-5 via
        // OCEAN_PROVIDER_FALLBACK) is just as much a reroute.
        let effective_selection = &effective.provider_config.selection;
        if effective_selection.provider != requested_provider
            || effective_selection.model != requested_model
        {
            let reason = "provider degraded at selection (missing credential or not ready)";
            control.requested_model = Some(requested_model.clone());
            control.requested_provider = Some(requested_provider.as_str().to_string());
            control.reroute_reason = Some(reason.to_string());
            if let Some(sink) = control.event_sink.as_ref() {
                let _ = sink.send(AgentEvent::ModelRerouted {
                    session_id: req.session_id.map(|s| s.to_string()),
                    requested: reroute_event_route(
                        &requested_model,
                        requested_provider.as_str(),
                        &effective_selection.model,
                    ),
                    effective: reroute_event_route(
                        &effective_selection.model,
                        effective_selection.provider.as_str(),
                        &requested_model,
                    ),
                    reason: reason.into(),
                });
            }
        }

        // Run the turn against the effective provider; on a pre-stream
        // connect-failure with a transient/availability error, fail over once to
        // the next ready alternate (bounded — see `run_turn_with_failover`). This
        // never fails over mid-stream: the moment any output streamed, the attempt
        // is final.
        let mut failure = FailedTurnOutput::default();
        let result = self
            .run_turn_with_failover(req.clone(), control, effective, &env, lease, &mut failure)
            .await;

        let response = match result {
            Ok((session_id, stdout, stderr, usage, stop_reason, model_rounds, activity)) => {
                // Bounded view of the tool calls the completed turn made, for
                // the daemon's post-turn advisor observer (OMP/AD01). Only a
                // turn that ran has one; every early return above ran no tool.
                PromptResponse {
                    request_id: Some(request_id),
                    ok: true,
                    session_id: Some(session_id),
                    code: Some(0),
                    stop_reason: stop_reason.into(),
                    model_rounds,
                    wall_ms: start.elapsed().as_millis() as u64,
                    stdout,
                    terminal_error: None,
                    stderr,
                    cwd,
                    usage,
                    tool_activity: activity.render(),
                }
            }
            Err(e) => {
                let (code, stop_reason) = prompt_error_status(&e);
                let error = e.to_string();
                let error = if error.is_empty() {
                    "agent turn failed without an error message".to_string()
                } else {
                    error
                };
                let mut stderr = failure.stderr;
                if !stderr.is_empty() && !stderr.ends_with('\n') {
                    stderr.push('\n');
                }
                stderr.push_str(&error);
                PromptResponse {
                    request_id: Some(request_id),
                    ok: false,
                    session_id: failure.session_id.or(req.session_id),
                    code: Some(code),
                    stop_reason: stop_reason.into(),
                    model_rounds: failure.model_rounds,
                    wall_ms: start.elapsed().as_millis() as u64,
                    stdout: failure.stdout,
                    terminal_error: Some(error),
                    stderr,
                    cwd,
                    usage: failure.usage,
                    // A failed turn is not reviewed: its partial activity
                    // stays with the transcript, not the advisor.
                    tool_activity: String::new(),
                }
            }
        };
        // Publish only after the dispatch path, including terminal errors.
        // The persistence helper still requires the matching unfinished identity.
        if let Err(error) = self.record_turn_completed_with_lease(lease, &response) {
            tracing::warn!(session_id = %lease.session_id(), %error, "could not persist the last turn outcome");
        }
        response
    }

    /// Selection-time provider failover (OCEAN-275).
    ///
    /// Given the effective per-turn state, returns a state whose provider is
    /// *ready* to serve the turn:
    /// - if the requested provider is already ready, returns it unchanged;
    /// - otherwise resolves the highest-priority ready *alternate* that
    ///   passes native dispatch controls, logs the reroute, and returns its state;
    /// - if no alternate is ready, returns `Err(message)` describing that **all**
    ///   providers are degraded — a clear failure instead of a silent hang or a
    ///   bare single-provider preflight error.
    ///
    /// This is the fully-safe failover point: it runs before any turn work, so
    /// swapping providers here can never replay output or side effects.
    ///
    /// `env` is the process-environment snapshot resolved once per turn; the
    /// fallback candidates are drawn from it so credentials line up with the
    /// primary's. Taking it as a parameter (rather than reading the process env
    /// here) keeps the policy deterministic and unit-testable. Refusal memory
    /// filters alternates only; an explicit ready primary may re-prove service.
    fn resolve_turn_state_with_failover(
        requested: RuntimeState,
        env: &ProviderEnv,
        quarantine: &ProviderRefusalQuarantine,
        now: Instant,
        control: &PromptControl,
        cwd: &str,
    ) -> Result<RuntimeState, String> {
        // Ready primary → use it as-is. This is the overwhelmingly common path
        // and adds only a readiness check (no env re-resolution).
        let Some(primary_detail) = Self::preflight_error_for(&requested) else {
            return Ok(requested);
        };

        // Primary is degraded. Look for a ready alternate, resolved from the same
        // environment the primary used (so credentials line up).
        let primary = requested.provider_config.selection.provider.clone();
        let primary_model = requested.provider_config.selection.model.clone();
        let candidates = quarantine.fallback_candidates(
            env,
            &requested.provider_config,
            now,
            control.fallback_policy(),
        );
        match compatible_fallback(candidates, control, cwd) {
            Some(alt_state) => {
                tracing::warn!(
                    primary_provider = primary.as_str(),
                    primary_model = %primary_model,
                    fallback_provider =
                        alt_state.provider_config.selection.provider.as_str(),
                    fallback_model = %alt_state.provider_config.selection.model,
                    "provider degraded at selection; routing turn to ready fallback provider"
                );
                Ok(alt_state)
            }
            None => {
                if control.exact_model {
                    return Err(primary_detail);
                }
                if let Some(fallback) = &control.agent_fallback {
                    return Err(fallback.unavailable(&primary_model, &primary_detail));
                }
                Err(format!(
                    "all providers degraded: {primary_detail}. No compatible ready fallback provider \
                     is configured (set credentials for an alternate, or configure \
                     {} to point at a ready one).",
                    ocean_providers::ENV_PROVIDER_FALLBACK
                ))
            }
        }
    }

    /// Run one turn against `state`, failing over once to the next ready
    /// alternate on a **pre-stream** availability failure (OCEAN-275).
    ///
    /// Bounded and safe:
    /// - the primary attempt runs first;
    /// - failover is attempted only when [`failover_eligible`] is true — i.e. the
    ///   attempt streamed *no* output (so no model output / tool side effect can
    ///   be replayed) **and** the error is transient/availability. A mid-stream
    ///   failure, a user/content error, or a cancellation is returned as-is;
    /// - at most ONE alternate is tried (the highest-priority ready provider
    ///   compatible with native dispatch controls), so failover can never fan out or
    ///   loop. If the alternate also fails, its error is returned.
    ///
    /// Unwrap the internal [`TurnFailure`] and keep the underlying error type
    /// when adding terminal context, so status mapping still sees `AgentError`.
    ///
    /// `env` is the same per-turn environment snapshot used for selection-time
    /// failover, so the connect-failure fallback draws from the identical
    /// candidate list.
    ///
    /// On `Err`, `failure` holds output and usage from the failed attempt, including what was already
    /// billed for (the rounds it completed and checkpointed); it stays zero
    /// when the attempt failed before any round finished.
    async fn run_turn_with_failover(
        &self,
        mut req: PromptRequest,
        mut control: PromptControl,
        state: RuntimeState,
        env: &ProviderEnv,
        lease: &SessionOperationLease,
        failure: &mut FailedTurnOutput,
    ) -> anyhow::Result<TurnOutcome> {
        // Pin an implicit new session once for the whole primary+fallback
        // attempt. Otherwise each dispatch mints independently, orphaning the
        // primary's durable accepted-user checkpoint on pre-stream failover.
        if req.session_id.is_none() {
            req.session_id = Some(lease.id);
            req.create_if_missing = true;
        }
        failure.session_id = req.session_id;

        let session_id = req
            .session_id
            .expect("run_turn_with_failover pins a session id");
        // One serialization guard owns the entire primary → optional fallback
        // transaction. Releasing it between attempts would let another turn
        // append after the primary's accepted-user checkpoint, so the fallback
        // could reuse the wrong row or fail its invariant check.
        anyhow::ensure!(
            lease.session_id() == session_id,
            "session operation lease does not match prompt session"
        );

        let attempted_provider = state.provider_config.selection.provider.clone();
        let (turn, effective_state) = match self
            .dispatch_turn(req.clone(), control.clone(), &state, false)
            .await
        {
            Ok(turn) => {
                self.provider_quarantine.clear(&attempted_provider);
                (turn, state)
            }
            Err(e) => {
                // Auth refusal is not availability, so record before that gate.
                self.note_auth_rejection(&e, &attempted_provider);
                if !failover_eligible(&e) {
                    // Mid-stream, user-error, or non-availability — final. Unwrap
                    // any TurnFailure wrapper so the caller sees the bare error.
                    let refusal = !control.exact_model
                        && control.agent_fallback.is_some()
                        && e.downcast_ref::<TurnFailure>()
                            .is_some_and(|turn| !turn.streamed_output)
                        && auth_rejection_status(&e).is_some();
                    let error = take_turn_failure(e, failure);
                    return if refusal {
                        let model = &state.provider_config.selection.model;
                        Err(error.context(control.with_requested_model_error(format!(
                            "{model} is not available (provider refused login)"
                        ))))
                    } else {
                        Err(error)
                    };
                }
                // A ready unrelated primary never waits on Claude's issuer.
                if ocean_providers::has_claude_fallback_matching(
                    env,
                    &state.provider_config.selection,
                    |selection| control.permits_fallback(selection),
                ) && !self
                    .provider_quarantine
                    .is_quarantined(&ProviderId::ClaudeCode, self.provider_now())
                {
                    oauth_refresh::ensure_native_claude_fresh(env.clone()).await;
                }
                // Pre-stream availability failure: try ONE ready alternate.
                let candidates = self.provider_quarantine.fallback_candidates(
                    env,
                    &state.provider_config,
                    self.provider_now(),
                    control.fallback_policy(),
                );
                let Some(alt_state) = compatible_fallback(candidates, &control, &req.cwd) else {
                    let reason = reroute_reason_for(&e);
                    let error = take_turn_failure(e, failure);
                    return if control.exact_model {
                        Err(error)
                    } else if let Some(fallback) = &control.agent_fallback {
                        let model = &state.provider_config.selection.model;
                        Err(error.context(
                            control.with_requested_model_error(fallback.unavailable(model, reason)),
                        ))
                    } else if attempted_provider == ProviderId::Mesh {
                        Err(error.context("The mesh model is not answering."))
                    } else {
                        Err(error)
                    };
                };
                tracing::warn!(
                    primary_provider = attempted_provider.as_str(),
                    fallback_provider =
                        alt_state.provider_config.selection.provider.as_str(),
                    fallback_model = %alt_state.provider_config.selection.model,
                    reason = reroute_reason_for(&e),
                    error = %e,
                    "provider call failed before streaming; failing over to ready alternate"
                );
                // OCEAN-275 honesty: announce the reroute on the event stream —
                // this is the path a 429'd/suspended provider takes, and it used
                // to swap models with zero operator-visible signal. The reason
                // is a FIXED class (rate limited / server error / connection
                // failed), never the raw provider error body, which can carry
                // upstream response content and credentials into durable storage.
                // Also record it on the session so a later session read shows
                // the requested model did not run.
                let reason = reroute_reason_for(&e).to_string();
                // Preserve the operator's ORIGINAL request across a second-stage
                // (pre-stream) reroute: if selection-time failover already
                // recorded A→B and B now fails pre-stream, keep A — never
                // overwrite it with B and lose what the operator asked for.
                if control.requested_model.is_none() {
                    control.requested_model = Some(state.provider_config.selection.model.clone());
                    control.requested_provider = Some(
                        state
                            .provider_config
                            .selection
                            .provider
                            .as_str()
                            .to_string(),
                    );
                }
                control.reroute_reason = Some(reason.clone());
                if let Some(sink) = control.event_sink.as_ref() {
                    // Same route-pair notion as the selection-time site: the
                    // alternate always differs in provider, but the MODEL ids
                    // can be identical — qualify both strings then, so the
                    // event never reads as a no-op.
                    let alt_selection = &alt_state.provider_config.selection;
                    let requested_model_str = control
                        .requested_model
                        .clone()
                        .unwrap_or_else(|| state.provider_config.selection.model.clone());
                    let requested_provider_str =
                        control.requested_provider.clone().unwrap_or_else(|| {
                            state
                                .provider_config
                                .selection
                                .provider
                                .as_str()
                                .to_string()
                        });
                    let _ = sink.send(AgentEvent::ModelRerouted {
                        session_id: req.session_id.map(|s| s.to_string()),
                        requested: reroute_event_route(
                            &requested_model_str,
                            &requested_provider_str,
                            &alt_selection.model,
                        ),
                        effective: reroute_event_route(
                            &alt_selection.model,
                            alt_selection.provider.as_str(),
                            &requested_model_str,
                        ),
                        reason,
                    });
                }
                // Single bounded retry on the alternate. Whatever it returns is
                // final (success or failure) — no further fan-out.
                // The primary already persisted the accepted user row. Reuse
                // it rather than appending the same prompt a second time.
                let alt_provider = alt_state.provider_config.selection.provider.clone();
                // The primary never streamed, so it made no tool call whose
                // activity a review would need; only the attempt that ran
                // contributes to the advisor's view.
                let turn = match self
                    .dispatch_turn(req.clone(), control.clone(), &alt_state, true)
                    .await
                {
                    Ok(turn) => {
                        self.provider_quarantine.clear(&alt_provider);
                        turn
                    }
                    Err(error) => {
                        self.note_auth_rejection(&error, &alt_provider);
                        return Err(take_turn_failure(error, failure));
                    }
                };
                (turn, alt_state)
            }
        };

        // Stop hooks (the ocean-hooks seam): the turn completed and persisted;
        // before releasing it, give configured `[[hooks.Stop]]` subprocesses a
        // chance to block the stop and continue the session with new input —
        // the generic "reply before you sleep" engagement gate external
        // channels (stitchpad pads, review queues, notifiers) plug into
        // without Ocean core knowing them. Still under the session lock, so
        // continuation turns are part of this turn's transaction. No hooks
        // configured → zero cost, identical behavior.
        Ok(self
            .run_stop_hook_continuations(turn, &req, &control, &effective_state)
            .await)
    }

    fn note_auth_rejection(&self, error: &anyhow::Error, provider: &ProviderId) {
        let Some(status) = auth_rejection_status(error) else {
            return;
        };
        tracing::warn!(
            provider = provider.as_str(),
            status,
            ttl_secs = PROVIDER_REFUSAL_TTL.as_secs(),
            "provider refused credentials; temporarily suppressing fallback target"
        );
        self.provider_quarantine
            .note_auth_rejected(provider, self.provider_now());
    }

    /// Fire `Stop` hooks for a just-completed turn and run bounded continuation
    /// turns while a hook blocks the stop.
    ///
    /// Contract (mirrors the de-facto local-agent Stop-hook protocol):
    /// - each hook gets `{cwd, session_id, stop_hook_active}` on stdin;
    /// - `{"decision":"block","reason":…}` continues the session with `reason`
    ///   as the next user message; anything else stops normally;
    /// - continuation turns fire the hooks again with `stop_hook_active: true`,
    ///   so a well-behaved hook (e.g. stitchpad's) self-limits to one block;
    /// - a hard iteration bound protects against a hook that always blocks;
    /// - everything is fail-open: hook warnings and continuation failures are
    ///   appended to stderr and never fail the already-completed turn.
    async fn run_stop_hook_continuations(
        &self,
        turn: TurnOutcome,
        req: &PromptRequest,
        control: &PromptControl,
        state: &RuntimeState,
    ) -> TurnOutcome {
        use ocean_hooks::{HookEvent, HookOutcome};

        /// Hard upper bound on hook-driven continuation turns per operator
        /// prompt, independent of hook behavior — a misconfigured hook that
        /// blocks unconditionally must not spin the session forever.
        const MAX_STOP_HOOK_CONTINUATIONS: usize = 4;

        let hooks = &self.settings.config.hooks;
        if hooks.count_for(HookEvent::Stop) == 0 {
            return turn;
        }
        let (
            session_id,
            mut stdout,
            mut stderr,
            mut usage,
            mut stop_reason,
            mut model_rounds,
            mut activity,
        ) = turn;
        let turn_budget = effective_max_turns(req.max_turns);
        let context = ocean_hooks::HookContext::new(req.cwd.clone(), session_id.to_string());
        let mut stop_hook_active = false;
        for _ in 0..=MAX_STOP_HOOK_CONTINUATIONS {
            let result =
                ocean_hooks::run_hooks(hooks, HookEvent::Stop, &context, stop_hook_active).await;
            for warning in result.warnings {
                tracing::warn!(%session_id, %warning, "stop hook warning");
                stderr.push_str(&format!("stop-hook: {warning}\n"));
            }
            let reason = match result.outcome {
                HookOutcome::Continue => break,
                HookOutcome::Block { reason } if reason.trim().is_empty() => break,
                HookOutcome::Block { reason } => reason,
            };
            let remaining = turn_budget.saturating_sub(model_rounds);
            if matches!(stop_reason, "max_turns" | "repeat") || remaining == 0 {
                tracing::info!(
                    %session_id,
                    model_rounds,
                    turn_budget,
                    "stop hook blocked turn release, but max_turns budget is exhausted"
                );
                if stop_reason != "repeat" {
                    stop_reason = "max_turns";
                }
                break;
            }
            tracing::info!(
                %session_id,
                reason_len = reason.len(),
                remaining_rounds = remaining,
                "stop hook blocked turn release; continuing session with hook reason"
            );
            let mut follow = req.clone();
            follow.prompt = reason;
            follow.session_id = Some(session_id);
            follow.create_if_missing = false;
            follow.max_turns = Some(remaining);
            // Continuations fire the hooks with `stop_hook_active: true`.
            stop_hook_active = true;
            match self
                .dispatch_turn(follow, control.clone(), state, false)
                .await
            {
                Ok((
                    _,
                    cont_stdout,
                    cont_stderr,
                    cont_usage,
                    cont_stop_reason,
                    cont_rounds,
                    cont_activity,
                )) => {
                    if !stdout.is_empty() && !stdout.ends_with('\n') {
                        stdout.push('\n');
                    }
                    stdout.push_str(&cont_stdout);
                    stderr.push_str(&cont_stderr);
                    add_continuation_usage(&mut usage, &cont_usage);
                    stop_reason = cont_stop_reason;
                    model_rounds = model_rounds.saturating_add(cont_rounds);
                    // The advisor reviews what the operator's prompt set in
                    // motion, continuation rounds included.
                    activity.extend(cont_activity);
                }
                Err(e) => {
                    // Fail-open: the operator's turn already completed and
                    // persisted; a failed continuation is reported, not fatal.
                    // The rounds it completed before failing were billed and
                    // checkpointed, so they count like any other.
                    let mut failure = FailedTurnOutput::default();
                    let e = take_turn_failure(e, &mut failure);
                    if !failure.stdout.is_empty() && !stdout.is_empty() && !stdout.ends_with('\n') {
                        stdout.push('\n');
                    }
                    stdout.push_str(&failure.stdout);
                    stderr.push_str(&failure.stderr);
                    add_continuation_usage(&mut usage, &failure.usage);
                    model_rounds = model_rounds.saturating_add(failure.model_rounds);
                    tracing::warn!(%session_id, error = %e, "stop-hook continuation turn failed");
                    stderr.push_str(&format!("stop-hook continuation failed: {e}\n"));
                    break;
                }
            }
        }
        (
            session_id,
            stdout,
            stderr,
            usage,
            stop_reason,
            model_rounds,
            activity,
        )
    }

    /// Dispatch a single turn to the fake echo path or the real agent loop,
    /// exactly as the pre-failover `prompt` did. Factored out so
    /// [`Self::run_turn_with_failover`] can invoke it for both the primary and
    /// the fallback provider without duplicating the fake-vs-real branching.
    /// Dispatch one provider attempt. The caller holds the session's turn lock
    /// across the complete primary/fallback transaction.
    ///
    /// The last element is the attempt's [`advisor_activity::AdvisorActivityView`]:
    /// a bounded projection of the tool calls this attempt made, read from the
    /// rows the attempt itself added to the transcript. It is the only thing the
    /// daemon's advisor learns about tool activity from; the attempt re-opens no
    /// permission decision and hands nothing onward but this read-only view.
    async fn dispatch_turn(
        &self,
        req: PromptRequest,
        control: PromptControl,
        snapshot: &RuntimeState,
        reuse_accepted_user: bool,
    ) -> anyhow::Result<TurnOutcome> {
        validate_dispatch_control(snapshot, &control, &req.cwd)?;
        approve_sandboxed_native_cli(&snapshot.model, &control, &req.cwd).await?;
        #[cfg(test)]
        self.test_dispatch_attempts
            .lock()
            .unwrap()
            .push(snapshot.provider_config.selection.provider.as_str());
        // Fake provider dispatch. The default `fake-ok` is a text-only echo that
        // never touches the runtime loop (`run_fake_prompt`). The OCEAN-130
        // `fake-tool` variant is different: it must trip the *real* permission
        // gate and run a *real* tool, so it routes through `run_prompt` like a
        // real provider — only with a deterministic `FakeToolProvider` injected
        // (no network, no key) that emits one `write` tool call.
        // The OCEAN-150 `fake-surface` variant likewise drives the real loop (it
        // emits a `surface_patch` tool call so the daemon's SurfacePatch SSE
        // bridge can be exercised end to end), so it routes through `run_prompt`.
        let is_fake = snapshot.provider_config.selection.provider == ProviderId::Fake;
        let is_fake_real_loop = is_fake
            && (snapshot.model.id == ocean_runtime::FAKE_TOOL_MODEL
                || snapshot.model.id == ocean_runtime::FAKE_SURFACE_MODEL);
        if is_fake && !is_fake_real_loop {
            self.run_fake_prompt(req, control, snapshot, reuse_accepted_user)
                .await
        } else {
            let mut snapshot = snapshot.clone();
            snapshot.refresh_local_context(&self.turn_env()).await;
            self.run_prompt(req, control, &snapshot, reuse_accepted_user)
                .await
        }
    }

    pub fn list_sessions(
        &self,
        workspace_root: Option<&str>,
    ) -> anyhow::Result<Vec<SessionSummary>> {
        self.session_index.list(workspace_root, None)
    }

    /// The whole list for the page after `cursor`, a session id. A later page gets
    /// it as the page before it did, so that reading a long list looks through the
    /// store once.
    pub fn list_sessions_for_page(
        &self,
        workspace_root: Option<&str>,
        cursor: Option<&str>,
    ) -> anyhow::Result<Vec<SessionSummary>> {
        let after = cursor.and_then(|cursor| SessionId::parse_str(cursor).ok());
        self.session_index.list(workspace_root, after)
    }

    /// Test-only observation: how often the session index and the resume load
    /// have read each session file in this runtime's store. Compiled only for
    /// this crate's own tests or under the `test-observe` feature, which
    /// production builds never enable.
    #[cfg(any(test, feature = "test-observe"))]
    pub fn session_file_reads(&self) -> std::collections::BTreeMap<PathBuf, usize> {
        session::read_observer::under(&session::sessions_dir(&self.config_dir))
    }

    /// Search persisted display transcript text without provider or embedding calls.
    pub fn search_history(
        &self,
        query: &str,
        limit: Option<usize>,
    ) -> anyhow::Result<Vec<HistorySearchHit>> {
        let query = query.trim();
        anyhow::ensure!(!query.is_empty(), "history search query cannot be empty");
        anyhow::ensure!(
            query.chars().count() <= MAX_HISTORY_SEARCH_QUERY_CHARS,
            "history search query exceeds {MAX_HISTORY_SEARCH_QUERY_CHARS} characters",
        );
        self.session_index.search(
            query,
            limit
                .unwrap_or(DEFAULT_HISTORY_SEARCH_LIMIT)
                .clamp(1, MAX_HISTORY_SEARCH_LIMIT),
        )
    }

    /// Resolve the workspace root for an arbitrary cwd. Exposed so callers
    /// (daemon, TUI) can ask "what workspace would my current cwd map to?"
    /// without depending on the private session module.
    pub fn workspace_root_for(&self, cwd: &Path) -> PathBuf {
        session::workspace_root(cwd)
    }

    // ---- Projects ----------------------------------------------------------

    /// Every registered project, newest-first (`updated_ms DESC, id DESC`).
    ///
    /// The on-disk index is an unordered array; this returns it in a stable,
    /// deterministic order so clients (and the cursor in [`Self::list_projects_page`])
    /// see a consistent sequence rather than filesystem/insertion order.
    pub fn list_projects(&self) -> anyhow::Result<Vec<Project>> {
        let mut projects = project::load_all(&self.config_dir)?;
        sort_projects_newest_first(&mut projects);
        Ok(projects)
    }

    /// One bounded page of projects (OCEAN-250).
    ///
    /// Projects are ordered newest-first (`updated_ms DESC, id DESC`) — the same
    /// stable order [`Self::list_projects`] returns — then sliced by the `after`
    /// cursor (a project id) and capped via [`clamp_list_limit`]. The returned
    /// [`Page`] carries `next_cursor` (the last returned project's id) and
    /// `has_more`; page to the end by repeating with `after = next_cursor`.
    pub fn list_projects_page(
        &self,
        after: Option<&str>,
        limit: Option<usize>,
    ) -> anyhow::Result<Page<Project>> {
        let all = self.list_projects()?;
        Ok(paginate_by_id(all, after, limit, |p| p.id.to_string()))
    }

    /// One project by id.
    pub fn find_project(&self, id: ProjectId) -> anyhow::Result<Option<Project>> {
        project::find_by_id(&self.config_dir, id)
    }

    /// The project that owns a given workspace directory, if any project claims
    /// it. This is the reverse of [`Self::find_project`] → `workspace_root`: it
    /// maps a session's bound `workspace_root` back to its owning project, so a
    /// client viewing a session can see (and link to) the project it belongs to
    /// without scanning the project list itself. `None` ⇒ the directory is not a
    /// project root (the session is project-less, which is valid).
    pub fn project_for_workspace(&self, workspace_root: &str) -> anyhow::Result<Option<Project>> {
        project::find_by_workspace(&self.config_dir, workspace_root)
    }

    /// Resolve the project that owns a session's workspace, following git
    /// worktrees back to their main checkout. First tries an exact stored-root
    /// match, then compares canonical roots (so macOS `/var` ↔ `/private/var`
    /// aliases do not lose ownership), and finally resolves the git common-dir's
    /// main worktree and canonically matches THAT. None on any git/lookup failure.
    pub fn owning_project_for_root(&self, workspace_root: &str) -> Option<Project> {
        Self::resolve_owning_project(workspace_root, &self.list_projects().ok()?, false)
    }

    fn resolve_owning_project(
        workspace_root: &str,
        projects: &[Project],
        include_ancestors: bool,
    ) -> Option<Project> {
        let exact_owner = |root: &str| projects.iter().find(|p| p.workspace_root == root).cloned();
        if let Some(project) = exact_owner(workspace_root) {
            return Some(project);
        }
        if projects.is_empty() {
            return None;
        }
        let workspace_canonical = std::fs::canonicalize(workspace_root).ok()?;
        let canonical_owner = |candidate: &Path| {
            projects.iter().find_map(|project| {
                let project_root = std::fs::canonicalize(&project.workspace_root).ok()?;
                (project_root == candidate).then(|| project.clone())
            })
        };
        if let Some(project) = canonical_owner(&workspace_canonical) {
            return Some(project);
        }
        if include_ancestors {
            let nearest = projects
                .iter()
                .filter_map(|project| {
                    let root = std::fs::canonicalize(&project.workspace_root).ok()?;
                    workspace_canonical
                        .starts_with(&root)
                        .then_some((root.components().count(), project))
                })
                .min_by_key(|(depth, _)| std::cmp::Reverse(*depth));
            if let Some((_, project)) = nearest {
                return Some(project.clone());
            }
        }

        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(workspace_root)
            .arg("rev-parse")
            .arg("--path-format=absolute")
            .arg("--git-common-dir")
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }

        let common_dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if common_dir.is_empty() {
            return None;
        }

        let common_dir = PathBuf::from(common_dir);
        let common_dir = if common_dir.is_absolute() {
            common_dir
        } else {
            Path::new(workspace_root).join(common_dir)
        };
        let common_dir = common_dir.canonicalize().ok()?;
        let main_root = common_dir.parent()?.canonicalize().ok()?;
        let main_root_str = main_root.to_string_lossy();
        let main_root_str = main_root_str.trim_end_matches(std::path::MAIN_SEPARATOR);
        if main_root_str.is_empty() {
            return None;
        }

        exact_owner(main_root_str).or_else(|| canonical_owner(&main_root))
    }

    fn local_memory_scope(&self, cwd: &str) -> ocean_memory::SessionMemoryScope {
        use ocean_memory::SessionMemoryScope;
        let Ok(projects) = self.list_projects() else {
            return SessionMemoryScope::Disabled;
        };
        Self::resolve_owning_project(cwd, &projects, true)
            .map_or(SessionMemoryScope::Operator, |project| {
                SessionMemoryScope::for_project(project.id)
            })
    }

    /// A cheap owning-project index: each project's `workspace_root` → the
    /// project, first-match-wins in stored order (mirrors
    /// [`Self::project_for_workspace`]'s exact-root semantics). Built from ONE
    /// `projects.json` read so a caller resolving many sessions' owners does a
    /// single load + O(1) lookups instead of one disk read AND a `git` spawn
    /// per session — the fix for `GET /v1/agent/sessions` taking ~10s to list
    /// a few hundred sessions (the per-row `owning_project_for_root` spawned a
    /// `git rev-parse` for every session that was not an exact project root).
    /// Exact-root grouping is all the session panel needs; worktree→main-repo
    /// resolution stays in the single-session detail path.
    pub fn owning_project_index(&self) -> anyhow::Result<HashMap<String, Project>> {
        let mut index: HashMap<String, Project> = HashMap::new();
        for project in project::load_all(&self.config_dir)? {
            if project.workspace_root.is_empty() {
                continue;
            }
            index
                .entry(project.workspace_root.clone())
                .or_insert(project);
        }
        Ok(index)
    }

    /// Create or replace a project (by id), stamping `updated_ms` to `now_ms`.
    pub fn upsert_project(&self, p: Project, now_ms: i64) -> anyhow::Result<Project> {
        project::upsert(&self.config_dir, p, now_ms)
    }

    /// Remove a project. `false` if it didn't exist. Sessions are untouched.
    pub fn delete_project(&self, id: ProjectId) -> anyhow::Result<bool> {
        project::delete(&self.config_dir, id)
    }

    /// Resolve the working directory for a turn given an optional `project_id`
    /// and the client-supplied `cwd`. This is the fix for the "everything
    /// reverts to the daemon's launch dir" bug: the daemon no longer falls back
    /// to its own process cwd.
    ///
    /// Precedence:
    /// 1. non-empty `requested_cwd` always wins (client may target a sub-dir of
    ///    the project, or work project-less as before);
    /// 2. else, if a `project_id` is given, the project's `workspace_root`;
    /// 3. else — no cwd and no project — an explicit error, never the daemon's
    ///    own `current_dir()`.
    pub fn resolve_cwd_for_turn(
        &self,
        project_id: Option<ProjectId>,
        requested_cwd: &str,
    ) -> anyhow::Result<String> {
        let trimmed = requested_cwd.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
        if let Some(id) = project_id {
            let proj = self
                .find_project(id)?
                .ok_or_else(|| anyhow::anyhow!("unknown project id {id}"))?;
            return Ok(proj.workspace_root);
        }
        anyhow::bail!(
            "no working directory: the turn supplied neither a cwd nor a project_id, \
             so there is nothing to bind the session to (the daemon will not guess)"
        )
    }

    /// One-shot legacy migration — safe to call repeatedly.
    pub fn migrate_legacy_sessions(&self) {
        session::migrate_legacy_sessions(&self.config_dir);
    }

    /// Prune on-disk session files older than `OCEAN_SESSION_TTL_DAYS` (default
    /// 90; `0` disables). Run opportunistically at startup, off the hot turn
    /// path, to bound disk growth on long-lived daemons (OCEAN-209). Returns
    /// the number of files pruned.
    pub fn session_file_gc(&self) -> usize {
        // Read OCEAN_SESSION_TTL_DAYS once, overflow-safely, here at the edge —
        // the GC function itself takes the resolved TTL as a parameter (OCEAN-211).
        session::session_file_gc(&self.config_dir, session::ttl_from_env())
    }

    pub fn session_detail(&self, id: SessionId) -> anyhow::Result<SessionDetail> {
        self.session_detail_optional(id)?.ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "session not found").into()
        })
    }

    /// Preserve absence separately from unreadable/corrupt storage.
    pub fn session_detail_optional(&self, id: SessionId) -> anyhow::Result<Option<SessionDetail>> {
        session::load_resumable(&self.config_dir, id)
            .map(|session| session.map(session::session_detail))
    }

    /// Part of a session: what a client needs to open one of any length at its
    /// newest messages and scroll back. Unlike the whole detail it leaves out
    /// the raw persisted messages.
    pub fn session_window(
        &self,
        id: SessionId,
        window: SessionWindow,
    ) -> anyhow::Result<Option<SessionDetail>> {
        session::load_resumable(&self.config_dir, id)
            .map(|session| session.map(|session| session::session_window(session, window)))
    }

    /// What a session did to its folder, as far as its record tells.
    pub fn session_work(&self, id: SessionId) -> anyhow::Result<Option<SessionWork>> {
        session::load_resumable(&self.config_dir, id)
            .map(|session| session.map(|session| SessionWork::of(&session)))
    }

    /// Read the persisted model/provider and explicit-pin provenance in one
    /// load so config projection and turn selection share the same authority.
    pub fn session_model_config_optional(
        &self,
        id: SessionId,
    ) -> anyhow::Result<Option<SessionModelConfig>> {
        session::load_resumable(&self.config_dir, id)
            .map(|session| session.map(SessionModelConfig::from_session))
    }

    /// Append a client-authored message to a persisted session outside the
    /// turn loop (the realtime voice agent's handoff notes, voice phases
    /// 2/3). Returns `Ok(false)` when no such session exists — the caller
    /// maps that to 404. Takes the same per-session lock as the run path so
    /// a concurrent turn's load→run→save can never drop the appended row.
    pub async fn append_session_message(
        &self,
        id: SessionId,
        text: String,
    ) -> anyhow::Result<bool> {
        let lease = self.session_operation(id).await;
        self.append_session_message_with_lease(&lease, text)
    }

    pub fn append_session_message_with_lease(
        &self,
        lease: &SessionOperationLease,
        text: String,
    ) -> anyhow::Result<bool> {
        let id = lease.id;
        let Some(mut session) = session::load_resumable(&self.config_dir, id)? else {
            return Ok(false);
        };
        session.messages.push(Message::user_text(text));
        session.updated_ms = ocean_protocol::now_ms();
        session::save(&self.config_dir, &session)?;
        Ok(true)
    }

    /// Pin a persisted session to a model + provider (session-config RPC v1,
    /// `PATCH /v1/agent/sessions/{id}/config`). Load-mutate-persist under the
    /// same per-session lock as the run path, so a concurrent turn's
    /// load→run→save can never clobber the pin (or vice versa). Returns
    /// `Ok(None)` when no such session exists — the caller maps that to 404.
    /// The caller resolves `provider` from the model catalog; this method
    /// stores the pair as given.
    pub async fn set_session_model(
        &self,
        id: SessionId,
        model: String,
        provider: String,
    ) -> anyhow::Result<Option<SessionDetail>> {
        let lease = self.session_operation(id).await;
        self.set_session_model_with_lease(&lease, model, provider)
    }

    pub fn set_session_model_with_lease(
        &self,
        lease: &SessionOperationLease,
        model: String,
        provider: String,
    ) -> anyhow::Result<Option<SessionDetail>> {
        let id = lease.id;
        let Some(mut session) = session::load_resumable(&self.config_dir, id)? else {
            return Ok(None);
        };
        session.set_model(model, provider);
        session::save(&self.config_dir, &session)?;
        Ok(Some(session::session_detail(session)))
    }

    /// Set a persisted session's user-authored display title (session-config
    /// RPC v1, `PATCH /v1/agent/sessions/{id}/config`). Load-mutate-persist
    /// under the same per-session lock as the run path, so a concurrent turn's
    /// load→run→save can never clobber the title (or vice versa). Marks the
    /// stored title [`session::TitleSource::User`] so automatic titling never
    /// replaces it. Returns `Ok(false)` when no such session exists — the
    /// caller maps that to 404.
    pub fn set_session_title_with_lease(
        &self,
        lease: &SessionOperationLease,
        title: &str,
    ) -> anyhow::Result<bool> {
        let id = lease.id;
        let Some(mut session) = session::load_resumable(&self.config_dir, id)? else {
            return Ok(false);
        };
        session.set_user_title(title);
        session::save(&self.config_dir, &session)?;
        Ok(true)
    }

    /// Set, complete or clear a persisted session's goal (session-config RPC v1).
    /// Holds the same per-session lease as the run path and leaves the model pin
    /// and `config_revision` alone. Returns the stored config and whether the
    /// goal changed, `Ok(None)` when no such session exists, and a
    /// [`SessionGoalError`] when the update is refused.
    pub fn update_session_goal_with_lease(
        &self,
        lease: &SessionOperationLease,
        update: SessionGoalUpdate,
    ) -> anyhow::Result<Option<(SessionModelConfig, bool)>> {
        let Some(mut session) = session::load_resumable(&self.config_dir, lease.id)? else {
            return Ok(None);
        };
        let changed = session.update_goal(update)?;
        if changed {
            session::save(&self.config_dir, &session)?;
        }
        Ok(Some((SessionModelConfig::from_session(session), changed)))
    }

    /// Write a handover of a session into its workspace, for the next session to
    /// start from. `changes` is what the session changed there. Returns
    /// `Ok(None)` when no such session exists, and a [`HandoffError`] when it
    /// cannot be handed over.
    pub fn write_handoff(
        &self,
        id: SessionId,
        note: Option<&str>,
        changes: &SessionDiff,
    ) -> anyhow::Result<Option<HandoffFile>> {
        session::load_resumable(&self.config_dir, id)?
            .map(|session| handoff::write(&session, note, changes))
            .transpose()
    }

    /// The newest handover in the workspace that holds `cwd`.
    pub fn latest_handoff(&self, cwd: &Path) -> anyhow::Result<Option<HandoffFile>> {
        handoff::latest(&session::workspace_root(cwd))
    }

    /// The instruction files a turn in `cwd` loads, in the order the model
    /// reads them.
    pub fn rules_files(
        &self,
        cwd: &Path,
        client_type: Option<&str>,
    ) -> anyhow::Result<Vec<RulesFile>> {
        system_prompt::rules_files(cwd, client_type, &self.config_dir)
    }

    /// Read the authoritative public session projection under the same mutation
    /// lane as turns/compact/config/message append. This is refresh-only: it
    /// performs no provider call and never changes persistence.
    pub async fn sync_session(
        &self,
        id: SessionId,
    ) -> anyhow::Result<Option<ocean_core::SessionSyncSnapshot>> {
        let lease = self.session_operation(id).await;
        self.sync_session_with_lease(&lease)
    }

    /// Persist admission for an existing session before handing off execution.
    pub fn record_turn_started_with_lease(
        &self,
        lease: &SessionOperationLease,
        request_id: RequestId,
        prompt: &str,
    ) -> anyhow::Result<()> {
        self.record_provenanced_turn_started_with_lease(lease, request_id, prompt, None, None, None)
    }

    /// [`Self::record_turn_started_with_lease`] with the admission's durable
    /// provenance: the resolved working directory, the folder-as-agent name
    /// (when the turn was admitted under one) and the marker origin
    /// ([`ocean_core::TURN_ORIGIN_ROOM`] /
    /// [`ocean_core::TURN_ORIGIN_CONTINUATION`]). Restart continuation reads
    /// all three back from the marker; see `turn_continuation.rs`.
    pub fn record_provenanced_turn_started_with_lease(
        &self,
        lease: &SessionOperationLease,
        request_id: RequestId,
        prompt: &str,
        cwd: Option<String>,
        agent: Option<String>,
        origin: Option<String>,
    ) -> anyhow::Result<()> {
        self.record_strict_provenanced_turn_started_with_lease(
            lease, request_id, prompt, cwd, agent, false, None, origin,
        )
    }

    /// [`Self::record_provenanced_turn_started_with_lease`] for a turn admitted
    /// under the strict named-agent contract or for exactly one model.
    #[allow(clippy::too_many_arguments)]
    pub fn record_strict_provenanced_turn_started_with_lease(
        &self,
        lease: &SessionOperationLease,
        request_id: RequestId,
        prompt: &str,
        cwd: Option<String>,
        agent: Option<String>,
        agent_strict: bool,
        exact_model: Option<String>,
        origin: Option<String>,
    ) -> anyhow::Result<()> {
        let session =
            session::load_resumable(&self.config_dir, lease.id)?.context("session not found")?;
        self.admit_provenanced_turn(
            session,
            request_id,
            prompt,
            cwd,
            agent,
            agent_strict,
            exact_model,
            origin,
        )?;
        *lease.admitted_request.lock().unwrap() = Some(request_id);
        Ok(())
    }

    /// [`Self::record_strict_provenanced_turn_started_with_lease`] for the first
    /// turn of a session, which it creates under the caller's reserved id. The
    /// dispatch path supplies the model route once provider selection runs.
    #[allow(clippy::too_many_arguments)]
    pub fn record_new_provenanced_turn_started_with_lease(
        &self,
        lease: &SessionOperationLease,
        request_id: RequestId,
        prompt: &str,
        cwd: &str,
        client_type: Option<String>,
        agent: Option<String>,
        agent_strict: bool,
        exact_model: Option<String>,
        origin: Option<String>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.session_exists_with_lease(lease)?,
            "session already exists"
        );
        let mut session = session::Session::new_with_route(lease.id, String::new(), String::new());
        session.bind_workspace(Path::new(cwd));
        session.client_type = Some(resolve_new_session_client_type(client_type));
        self.admit_provenanced_turn(
            session,
            request_id,
            prompt,
            Some(cwd.to_owned()),
            agent,
            agent_strict,
            exact_model,
            origin,
        )?;
        *lease.admitted_request.lock().unwrap() = Some(request_id);
        Ok(())
    }

    fn admit_turn(
        &self,
        session: session::Session,
        request_id: RequestId,
        prompt: &str,
    ) -> anyhow::Result<()> {
        self.admit_provenanced_turn(session, request_id, prompt, None, None, false, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn admit_provenanced_turn(
        &self,
        mut session: session::Session,
        request_id: RequestId,
        prompt: &str,
        cwd: Option<String>,
        agent: Option<String>,
        agent_strict: bool,
        exact_model: Option<String>,
        origin: Option<String>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            session.durable_turn.as_ref().is_none_or(|turn| {
                // A settled marker admits only a NEW request id: its turn is
                // over and is never re-admitted as itself. That is what lets
                // a restart continuation succeed it. An OPEN marker may be
                // re-admitted only as the very same turn (same request id,
                // not yet accepted, same prompt).
                turn.request_id != request_id
                    || (turn.finished_ms.is_none()
                        && turn.accepted_user_boundary.is_none()
                        && turn.prompt == prompt)
            }),
            "turn identity conflicts with admission"
        );
        let superseded = session
            .durable_turn
            .as_ref()
            .is_some_and(|turn| turn.request_id != request_id);
        Self::mark_turn_started(
            &mut session,
            request_id,
            prompt,
            cwd,
            agent,
            agent_strict,
            exact_model,
            origin,
        );
        if superseded {
            // Any successor turn — the user's own, or the daemon's
            // continuation — consumes the restart continuation the startup
            // sweep owed the interrupted one.
            session.pending_continuation = None;
        }
        session::save(&self.config_dir, &session)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn mark_turn_started(
        session: &mut session::Session,
        request_id: RequestId,
        prompt: &str,
        cwd: Option<String>,
        agent: Option<String>,
        agent_strict: bool,
        exact_model: Option<String>,
        origin: Option<String>,
    ) {
        if session
            .durable_turn
            .as_ref()
            .is_some_and(|turn| turn.request_id == request_id)
        {
            return;
        }
        let now = ocean_protocol::now_ms();
        session.durable_turn = Some(ocean_core::DurableSessionTurn {
            request_id,
            started_ms: now,
            finished_ms: None,
            prompt: prompt.to_owned(),
            accepted_user_boundary: None,
            origin,
            cwd,
            agent,
            agent_strict,
            exact_model,
        });
        session.updated_ms = now;
        session.last_turn_status = Some("running".into());
        session.last_turn_error = None;
        session.last_turn_model_rounds = None;
    }

    /// Startup only, read-only: the unfinished-turn candidates
    /// [`Self::interrupt_unfinished_turns`] is about to settle, read before it
    /// rewrites them. A caller that continues an interrupted turn takes its
    /// persisted identity from here, then still runs the sweep. An unreadable
    /// store yields nothing here and is reported by the sweep.
    pub fn interrupted_turn_sessions(&self) -> Vec<session::Session> {
        self.session_index
            .unfinished()
            .map(|(sessions, _)| sessions)
            .unwrap_or_default()
    }

    /// Startup only: reconcile abandoned marked turns before accepting work.
    /// Never infer an interruption from a historical markerless session. A
    /// failure for one session is returned in the error list without stopping
    /// recovery of later sessions.
    pub fn interrupt_unfinished_turns(&self) -> Vec<anyhow::Error> {
        let (sessions, mut errors) = match self.session_index.unfinished() {
            Ok(result) => result,
            Err(error) => return vec![error],
        };
        for mut session in sessions {
            let turn = session.durable_turn.as_mut().expect("unfinished candidate");
            let now = ocean_protocol::now_ms();
            turn.finished_ms = Some(now);
            // The daemon may have been down for hours since.
            let last_saved_ms = std::mem::replace(&mut session.updated_ms, now);
            session.last_turn_status = Some("interrupted".into());
            session.last_turn_error = Some("daemon_restarted".into());
            // #635: an interrupted ordinary turn is owed one continuation,
            // decided and persisted here so a daemon that exits before
            // admitting it still finds the decision on the next boot. Room
            // work cards and already-spent continuations are not owed one.
            session.pending_continuation = Self::pending_continuation_for(&session);
            match session::save(&self.config_dir, &session) {
                Ok(_) => drop(self.turn_hooks.ended(&session, last_saved_ms)),
                Err(error) => {
                    errors.push(error.context(format!("recovering session {}", session.id)))
                }
            }
        }
        errors
    }

    /// The continuation the sweep owes a just-settled session, if any. A Room
    /// work card needs live Room authority this path cannot revalidate, and an
    /// interrupted continuation has already had its one retry, so neither is
    /// owed another.
    fn pending_continuation_for(session: &session::Session) -> Option<PendingContinuation> {
        let turn = session.durable_turn.as_ref()?;
        if matches!(
            turn.origin.as_deref(),
            Some(TURN_ORIGIN_ROOM | TURN_ORIGIN_CONTINUATION)
        ) {
            return None;
        }
        let cwd = turn
            .cwd
            .clone()
            .or_else(|| session.cwd.clone())
            .or_else(|| session.workspace_root.clone())?;
        let (context, full_request) = turn.quoted_request();
        Some(PendingContinuation {
            request_id: turn.request_id,
            cwd,
            agent: turn.agent.clone(),
            agent_strict: turn.agent_strict,
            exact_model: turn.exact_model.clone(),
            context,
            full_request,
        })
    }

    /// Test seam: load a session's authoritative copy for direct mutation,
    /// to be written back with [`Self::save_session_for_test`].
    #[doc(hidden)]
    pub fn session_write_for_test(&self, id: SessionId) -> StoredSession {
        session::load_resumable(&self.config_dir, id)
            .expect("session store")
            .expect("session")
    }

    /// Test seam: write back a session mutated through
    /// [`Self::session_write_for_test`].
    #[doc(hidden)]
    pub fn save_session_for_test(&self, session: StoredSession) {
        session::save(&self.config_dir, &session).expect("session save");
    }

    /// Startup only, read-only: every authoritative session copy the last
    /// sweep left owing a restart continuation.
    pub fn pending_continuations(&self) -> Vec<(SessionId, PendingContinuation)> {
        self.session_index
            .owing_continuation()
            .map(|(sessions, _)| {
                sessions
                    .into_iter()
                    .filter_map(|session| {
                        session
                            .pending_continuation
                            .map(|pending| (session.id, pending))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Clear the restart continuation owed to a session, under its operation
    /// lease like every other write. A `failure` ends the interrupted turn as
    /// failed for that reason; without one its outcome stands. False when the
    /// continuation is no longer owed, and then nothing changes.
    pub fn clear_pending_continuation_with_lease(
        &self,
        lease: &SessionOperationLease,
        request_id: RequestId,
        failure: Option<String>,
    ) -> anyhow::Result<bool> {
        let mut session =
            session::load_resumable(&self.config_dir, lease.id)?.context("session not found")?;
        if session
            .pending_continuation
            .as_ref()
            .is_none_or(|pending| pending.request_id != request_id)
        {
            return Ok(false);
        }
        session.pending_continuation = None;
        if failure.is_some() {
            session.last_turn_status = Some("failed".into());
            session.last_turn_error = failure;
        }
        session.updated_ms = ocean_protocol::now_ms();
        session::save(&self.config_dir, &session)?;
        Ok(true)
    }

    /// Save terminal status using the same lease as the turn transcript.
    pub fn record_turn_completed_with_lease(
        &self,
        lease: &SessionOperationLease,
        result: &PromptResponse,
    ) -> anyhow::Result<()> {
        if result.session_id != Some(lease.id) {
            return Ok(());
        }
        let Some(mut session) = session::load_resumable(&self.config_dir, lease.id)? else {
            return Ok(());
        };
        let Some(turn) = session.durable_turn.as_mut() else {
            return Ok(());
        };
        if Some(turn.request_id) != result.request_id
            || turn.finished_ms.is_some()
            || session.last_turn_status.as_deref() != Some("running")
        {
            return Ok(());
        }
        let now = ocean_protocol::now_ms();
        turn.finished_ms = Some(now);
        session.updated_ms = now;
        session.last_turn_status = Some(
            match (result.stop_reason.as_str(), result.ok) {
                ("max_turns", _) => "max_turns",
                ("repeat", _) => "repeat",
                (_, true) => "completed",
                (_, false) => "failed",
            }
            .into(),
        );
        session.last_turn_error = result.saved_failure();
        session.last_turn_model_rounds = Some(result.model_rounds);
        session::save(&self.config_dir, &session)?;
        *lease.ended.lock().unwrap() = self.turn_hooks.ended(&session, now);
        Ok(())
    }

    /// Check existence/readability without constructing the unbounded ordinary
    /// `SessionDetail` projection. Callers already hold the matching lane.
    pub fn session_exists_with_lease(&self, lease: &SessionOperationLease) -> anyhow::Result<bool> {
        Ok(session::load_resumable(&self.config_dir, lease.id)?.is_some())
    }

    /// Read persisted cumulative model rounds under the session's operation lease.
    pub fn session_model_rounds_with_lease(
        &self,
        lease: &SessionOperationLease,
    ) -> anyhow::Result<u32> {
        Ok(session::load_resumable(&self.config_dir, lease.id)?
            .map(|session| session.model_rounds)
            .unwrap_or(0))
    }

    /// Read a synchronized public snapshot while the caller retains the
    /// matching operation lease across daemon-side fence capture.
    pub fn sync_session_with_lease(
        &self,
        lease: &SessionOperationLease,
    ) -> anyhow::Result<Option<ocean_core::SessionSyncSnapshot>> {
        Ok(session::load_resumable(&self.config_dir, lease.id)?
            .as_ref()
            .map(session::session_sync_snapshot))
    }

    /// Compact a session to a model-generated summary and recent window.
    /// Checkpoint-enabled sessions retain their original transcript and store
    /// compaction in the provider projection. Uses the configured model in a
    /// one-shot no-tools call. The session is saved atomically; if interrupted
    /// mid-compact the prior state survives.
    ///
    /// Failure posture: unknown session, provider-not-ready, provider errors,
    /// timeouts, and empty summaries all return `ok:false` WITHOUT touching the
    /// stored transcript. Corrupt session storage is an `Err` (never wiped).
    /// When the whole transcript already fits inside the protected window the
    /// call is an `ok:true` no-op and no model call is made.
    pub async fn compact_session(
        &self,
        id: SessionId,
    ) -> anyhow::Result<ocean_core::CompactResponse> {
        let guard = self.session_lock(id).lock_owned().await;
        let lease = SessionOperationLease::new(id, guard);
        self.compact_session_with_lease(&lease).await
    }

    /// Non-blocking compact admission. `Err(SessionOperationBusy)` means some
    /// turn/config/message/compact operation already owns this session lane.
    pub async fn try_compact_session(
        &self,
        id: SessionId,
    ) -> Result<anyhow::Result<ocean_core::CompactResponse>, SessionOperationBusy> {
        let lease = self.try_session_operation(id)?;
        Ok(self.compact_session_with_lease(&lease).await)
    }

    pub async fn compact_session_with_lease(
        &self,
        lease: &SessionOperationLease,
    ) -> anyhow::Result<ocean_core::CompactResponse> {
        use futures::StreamExt as _;
        let id = lease.id;
        use ocean_protocol::{stream_simple, AssistantMessageEvent, Context, StreamOptions};
        let start = std::time::Instant::now();
        let fail = |stderr: String, start: &std::time::Instant| ocean_core::CompactResponse {
            ok: false,
            session_id: id,
            wall_ms: start.elapsed().as_millis() as u64,
            elided_messages: 0,
            stderr,
            sync: None,
            fence: None,
        };

        let Some(session) = session::load_resumable(&self.config_dir, id)? else {
            return Ok(fail("session not found".into(), &start));
        };

        let mut snapshot = self.snapshot();
        let config = SessionModelConfig::from_session(session.clone());
        if config.is_session_pinned(&snapshot.model.id) {
            snapshot = match self.resolve_state_for_model(&config.model_spec()) {
                Ok(state) => state,
                Err(error) => return Ok(fail(format!("compact: {error}"), &start)),
            };
        }
        snapshot.refresh_local_context(&self.turn_env()).await;
        let model = snapshot.model.clone();

        // Protected window FIRST: if nothing would be elided (short session),
        // compacting would only grow the transcript — return a no-op without
        // spending a model call.
        let mut active_messages = session.active_messages();
        let selection = &snapshot.provider_config.selection;
        strip_unsent_thinking(&selection.provider, None, &mut active_messages);
        let split = compact_protected_split(&active_messages, model.context_window);
        if split == 0 {
            let sync = session::session_sync_snapshot(&session);
            return Ok(ocean_core::CompactResponse {
                ok: true,
                session_id: id,
                wall_ms: start.elapsed().as_millis() as u64,
                elided_messages: 0,
                stderr: "nothing to compact: the transcript fits in the protected window".into(),
                sync: Some(sync),
                fence: None,
            });
        }

        // Readiness preflight — fail closed with a clear reason instead of a
        // raw transport error when the provider has no usable credential.
        if let Some(reason) = Self::preflight_error_for(&snapshot) {
            return Ok(fail(reason, &start));
        }

        // Shape the transcript for the one-shot summarize call exactly like a
        // real turn would: strip stored assistant thinking on routes that must
        // not see it replayed (provider encoders drop cross-provider thinking,
        // this keeps the request minimal), then end on an explicit user
        // instruction so providers that require a trailing user message accept
        // the request. DeepSeek ignores reasoning in a request without tools, so
        // there it must not use up the summary budget either.
        let mut summarize_messages = active_messages;
        if should_strip_assistant_thinking(&selection.provider, &selection.model)
            || selection.provider == ProviderId::DeepSeek
        {
            strip_assistant_thinking_content(&mut summarize_messages);
        }
        summarize_messages.push(Message::user_text(
            "Summarize the conversation above now, following the system instructions.",
        ));

        let mut ctx = Context {
            system_prompt: Some(
                "You are a session summarizer. Summarize this conversation concisely, \
                 preserving key facts, decisions, open tasks, and the user's goals. \
                 Output a plain text summary without markdown formatting."
                    .into(),
            ),
            messages: summarize_messages,
            tools: Vec::new(),
            dynamic_tool_declarations: Vec::new(),
            tool_choice: Default::default(),
        };

        // Reserve the summary output and system prompt before dispatch, just as
        // a normal turn does. Unlike a live turn, compaction must refuse if this
        // budget would drop source history that its summary would replace.
        let summary_max_tokens = (model.max_tokens / 4).max(1);
        let source_message_count = ctx.messages.len();
        ctx.messages = ocean_runtime::agent_loop::trim_to_context_window(
            &ctx.messages,
            ctx.system_prompt.as_deref().unwrap_or_default(),
            model.context_window,
            summary_max_tokens,
        );
        // A summary can replace history only if the provider receives all of
        // that history. A suffix-only request (even one with some source left)
        // would silently discard unsummarized facts when the session is saved.
        if ctx.messages.len() != source_message_count {
            return Ok(fail(
                "compact: complete conversation does not fit the summary input budget; history unchanged".into(),
                &start,
            ));
        }

        // Full credential wiring, mirroring `complete_once`: api key, provider
        // base URL, auth method, and the codex account header when present.
        // `session_id` keeps provider prompt-cache routing stable for the
        // session being compacted.
        let mut options = StreamOptions {
            max_tokens: Some(summary_max_tokens),
            api_key: snapshot.api_key.clone(),
            readiness_provider: Some(snapshot.provider_config.selection.provider.as_str().into()),
            readiness_observer: Some(readiness_observer(
                &self.config_dir,
                snapshot.provider_config.selection.provider.clone(),
            )),
            base_url: Some(snapshot.provider_config.selection.base_url.clone()),
            hub_upstream_api: snapshot.hub_upstream_api.clone(),
            auth: auth_method_for(&snapshot.provider_config),
            session_id: Some(id.to_string()),
            ..Default::default()
        };
        if let Some(account_id) = &snapshot.provider_config.account_id {
            options
                .headers
                .insert("chatgpt-account-id".into(), account_id.clone());
        }

        // One-shot, no-tools, bounded by the same wall-clock budget as a
        // provider round in a real turn. Provider trouble of any kind returns
        // `ok:false` and leaves the stored transcript untouched.
        let summarize = async {
            #[cfg(test)]
            let stream_res = match self.test_compact_provider.as_ref() {
                Some(provider) => provider.0.stream(&model, &ctx, &options).await,
                None => stream_simple(&model, &ctx, &options).await,
            };
            #[cfg(not(test))]
            let stream_res = stream_simple(&model, &ctx, &options).await;

            let mut stream = match stream_res {
                Ok(stream) => stream,
                Err(e) => return Err(format!("compact: provider dispatch failed: {e}")),
            };
            let mut text = String::new();
            while let Some(event) = stream.next().await {
                match event {
                    Ok(AssistantMessageEvent::TextDelta { delta, .. }) => text.push_str(&delta),
                    Ok(AssistantMessageEvent::Done { message, .. }) => {
                        // Some providers emit only a terminal message and no
                        // deltas — fall back to the finalized text.
                        if text.is_empty() {
                            for c in &message.content {
                                if let Content::Text { text: t } = c {
                                    text.push_str(t);
                                }
                            }
                        }
                        break;
                    }
                    Ok(AssistantMessageEvent::Error { error, .. }) => {
                        return Err(error
                            .error_message
                            .unwrap_or_else(|| "compact: provider error".into()));
                    }
                    Ok(_) => {}
                    Err(e) => return Err(format!("compact: provider stream failed: {e}")),
                }
            }
            Ok(text)
        };
        let summary = match tokio::time::timeout(
            std::time::Duration::from_secs(COMPACT_TIMEOUT_SECS),
            summarize,
        )
        .await
        {
            Ok(Ok(text)) => text.trim().to_string(),
            Ok(Err(stderr)) => return Ok(fail(stderr, &start)),
            Err(_elapsed) => {
                return Ok(fail(
                    format!("compact: model call timed out after {COMPACT_TIMEOUT_SECS}s"),
                    &start,
                ))
            }
        };

        if summary.is_empty() {
            return Ok(fail(
                "compact: model returned an empty summary".into(),
                &start,
            ));
        }

        let elided_messages = split as u64;
        let summary = Message::Assistant(ocean_protocol::AssistantMessage {
            content: vec![Content::text(summary)],
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: ocean_protocol::Usage::default(),
            stop_reason: ocean_protocol::StopReason::Stop,
            error_message: None,
            timestamp: ocean_protocol::now_ms(),
        });
        let mut updated = session;
        if let Some(history) = &mut updated.context_history {
            history.compact(split, summary);
        } else {
            // Preserve the legacy compact format for sessions without checkpoint history.
            if let Some(turn) = updated.durable_turn.as_mut() {
                turn.accepted_user_boundary = turn
                    .accepted_user_boundary
                    .filter(|boundary| *boundary > split)
                    .map(|boundary| boundary - split + 2);
            }
            updated.messages.splice(
                ..split,
                [Message::user_text(session::COMPACTED_NOTICE), summary],
            );
            updated.rows_dropped = true;
        }
        if let Some(mut record) = updated.context.take() {
            let mut history = updated.active_messages();
            strip_unsent_thinking(&selection.provider, None, &mut history);
            if should_strip_assistant_thinking(&selection.provider, &selection.model) {
                strip_assistant_thinking_content(&mut history);
            }
            context_record::compacted(&mut record, &history);
            updated.context = Some(record);
        }
        updated.updated_ms = ocean_protocol::now_ms();
        session::save(&self.config_dir, &updated)?;
        let sync = session::session_sync_snapshot(&updated);

        Ok(ocean_core::CompactResponse {
            ok: true,
            session_id: id,
            wall_ms: start.elapsed().as_millis() as u64,
            elided_messages,
            stderr: String::new(),
            sync: Some(sync),
            fence: None,
        })
    }

    /// Explicitly mint a session container *before* any turn is run, per the
    /// ecosystem contract. Mirrors the implicit create-on-turn path's session
    /// setup (mint id → `bind_workspace(cwd)` → persist) but runs no agent loop
    /// and stores no messages — the session starts empty.
    ///
    /// Like the implicit path, this always mints a *fresh* session id; it does
    /// not adopt an existing session that happens to share a workspace. The
    /// surface owns the returned `session_id` and threads it onto every turn.
    ///
    /// `client_type`, when supplied and non-blank, is recorded on the session
    /// so the first turn's surface profile is correct even if that turn omits
    /// it. When omitted or blank, new sessions are tagged `"headless"` so
    /// `None` remains reserved for legacy session files.
    pub fn create_session(
        &self,
        cwd: &str,
        client_type: Option<String>,
    ) -> anyhow::Result<(SessionId, String, Option<String>)> {
        self.create_session_with_model(cwd, client_type, None)
    }

    /// Atomically mint a session with an optional already-resolved catalog
    /// model/provider pair. Explicit model creation advances config revision to
    /// one in the same persisted write; no post-create PATCH window exists.
    pub fn create_session_with_model(
        &self,
        cwd: &str,
        client_type: Option<String>,
        initial_model: Option<(String, String)>,
    ) -> anyhow::Result<(SessionId, String, Option<String>)> {
        anyhow::ensure!(
            !cwd.trim().is_empty(),
            "cannot create a session: no working directory to bind it to"
        );
        let snapshot = self.snapshot();
        // The id is freshly minted and not yet known to any client, so no turn
        // can be racing it — no per-session lock is needed here (unlike the
        // run path, which serializes load→run→save on an id a client may
        // already be steering).
        let session_id = SessionId::new_v4();
        // Same route rule as the run paths: with no explicit model the pin is
        // the global selection's ROUTE (e.g. claude-code), not the wire
        // model's protocol provider (anthropic). An explicit pair goes through
        // `set_model`, which already stores exactly what the caller passed.
        let mut session = session::Session::new_with_route(
            session_id,
            snapshot.model.id.clone(),
            snapshot
                .provider_config
                .selection
                .provider
                .as_str()
                .to_string(),
        );
        if let Some((model, provider)) = initial_model {
            session.set_model(model, provider);
        }
        session.bind_workspace(Path::new(cwd));
        session.client_type = Some(resolve_new_session_client_type(client_type));
        session::save(&self.config_dir, &session)?;
        Ok((session.id, cwd.to_string(), session.client_type))
    }

    /// Readiness preflight for a *specific* resolved state, so a per-turn model
    /// override (OCEAN-36) is checked against the model that will actually run —
    /// not the global one. Returns `None` when ready, else a human-readable
    /// reason.
    fn preflight_error_for(snapshot: &RuntimeState) -> Option<String> {
        let readiness = snapshot.provider_config.readiness();
        if readiness.ok {
            return None;
        }

        let detail = readiness
            .error
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| "provider is not ready".to_string());
        Some(format!(
            "provider readiness failed for provider {} model {}: {detail}",
            readiness.provider.as_str(),
            readiness.model
        ))
    }

    fn initialize_admitted_route(
        session: &mut session::Session,
        control: &PromptControl,
        snapshot: &RuntimeState,
    ) {
        // A daemon-created admission has no route until dispatch selects one.
        // Preserve the requested route on failover, just as for direct creation.
        if session.model.is_empty() && session.provider.is_empty() && session.durable_turn.is_some()
        {
            session.model = control
                .requested_model
                .clone()
                .unwrap_or_else(|| snapshot.model.id.clone());
            session.provider = requested_provider_route(snapshot, control);
        }
    }

    async fn run_fake_prompt(
        &self,
        req: PromptRequest,
        control: PromptControl,
        snapshot: &RuntimeState,
        reuse_accepted_user: bool,
    ) -> anyhow::Result<TurnOutcome> {
        anyhow::ensure!(!req.prompt.trim().is_empty(), "prompt cannot be empty");

        let session_id = req.session_id.unwrap_or_else(SessionId::new_v4);

        let supplied = req.session_id.is_some();
        // When a REROUTED turn creates the session, the inherited pin is the
        // REQUESTED route (what selection would have run without failover),
        // not the substitute that actually ran — otherwise the fallback (≠
        // global model) reads as a pin and the session stays on it forever.
        // The requested route travels on the control (set by `prompt_inner` /
        // `run_turn_with_failover`); `control.requested_model` being set is
        // exactly the reroute signal. An ordinary creating turn, and every
        // resumed turn, keeps today's behavior: inherit the effective
        // snapshot's route / keep the stored pin untouched.
        let (mut session, created_new) =
            match session::load_resumable(&self.config_dir, session_id)? {
                Some(existing) => (existing, false),
                None if !supplied || req.create_if_missing => {
                    let fresh = match control.requested_model.clone() {
                        Some(requested) => session::Session::new_with_route(
                            session_id,
                            requested,
                            requested_provider_route(snapshot, &control),
                        ),
                        // Ordinary creation still pins the ROUTE (selection provider),
                        // never the wire model's protocol provider — a claude-code
                        // OAuth selection must persist `provider = "claude-code"`, not
                        // the Anthropic protocol id its wire model carries. This write
                        // happens BEFORE the provider call (accepted-user checkpoint),
                        // so it is the pin a pre-stream failover leaves behind.
                        None => session::Session::new_with_route(
                            session_id,
                            snapshot.model.id.clone(),
                            snapshot
                                .provider_config
                                .selection
                                .provider
                                .as_str()
                                .to_string(),
                        ),
                    };
                    (fresh, true)
                }
                None => anyhow::bail!("session not found: {session_id}"),
            };
        Self::initialize_admitted_route(&mut session, &control, snapshot);
        // The daemon's DurableTurnGuard already wrote this marker under the
        // session lease. This in-runtime re-mark only fills a markerless
        // legacy session (or a plain direct call) with no provenance.
        if let Some(request_id) = req.request_id {
            Self::mark_turn_started(
                &mut session,
                request_id,
                &req.prompt,
                Some(req.cwd.clone()),
                None,
                false,
                None,
                None,
            );
        }
        session.bind_workspace(Path::new(&req.cwd));
        settle_client(&mut session, created_new, req.client_type.as_deref());

        // Record what ACTUALLY ran in the separate effective fields, and any
        // failover reroute, so `GET /v1/sessions/{id}` reports the reroute.
        // `model`/`provider` are the session's AUTHORITATIVE pin (read by
        // `SessionModelConfig::from_session` for daemon turn selection) and are
        // NEVER overwritten here — a failover substitution must stay temporary,
        // not become a durable model change. `effective_provider` carries the
        // ROUTE that ran (`snapshot.provider_config.selection.provider`, e.g.
        // "claude-code"), not the wire protocol provider of `snapshot.model`
        // (e.g. "anthropic"), so OAuth routes stay distinguishable in the
        // report. A reroute is signalled by `requested_model`/`reroute_reason`
        // being present — `requested_model` may EQUAL `model` (the pin is the
        // requested route by design), so equality is not the reroute test.
        session.effective_model = Some(snapshot.model.id.clone());
        session.effective_provider = Some(
            snapshot
                .provider_config
                .selection
                .provider
                .as_str()
                .to_string(),
        );
        session.requested_model = control.requested_model.clone();
        session.reroute_reason = control.reroute_reason.clone();

        let stdout = "OCEAN_FAKE_OK\n".to_string();

        let mut messages = session.messages.clone();
        // Everything past this index is this turn's; the advisor's view reads
        // only that slice, so no earlier turn's tool calls leak in.
        let turn_start = messages.len();
        if reuse_accepted_user {
            anyhow::ensure!(
                matches!(messages.last(), Some(Message::User { .. })),
                "fallback session is missing its accepted user turn"
            );
        } else {
            messages.push(Message::user_text(req.prompt));
        }
        if let Some(turn) = session.durable_turn.as_mut() {
            turn.accepted_user_boundary.get_or_insert(messages.len());
        }
        session.replace_messages(messages.clone());
        session::save(&self.config_dir, &session)?;
        // OCEAN-127: emit the assistant text as a streaming delta, exactly like
        // the real provider path does. `run_prompt` streams the model's reply
        // through `AgentEvent::TextDelta`, which the daemon bridge converts into
        // `AgentTurnEvent::AssistantTextDelta` on the scoped `?session_id=`
        // stream. The fake path used to synthesize the assistant message in
        // place and emit nothing, so a scoped subscriber saw only
        // `turn_started` + `turn_finished` and the reply never rendered. Emit a
        // single text delta here so the fake provider behaves like a real one
        // for surfaces (TUI, web) that render the transcript off the scoped
        // stream.
        if let Some(sink) = control.event_sink.as_ref() {
            // The session id is stamped on every runtime event (OCEAN-54); the
            // daemon bridge re-uses it to scope the AssistantTextDelta.
            let _ = sink.send(AgentEvent::TextDelta {
                session_id: Some(session_id.to_string()),
                delta: stdout.trim_end().to_string(),
            });
        }

        messages.push(Message::Assistant(AssistantMessage {
            content: vec![Content::text(stdout.trim_end())],
            api: snapshot.model.api.clone(),
            provider: snapshot.model.provider.clone(),
            model: snapshot.model.id.clone(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: ocean_protocol::now_ms(),
        }));
        // First user turn names the session (see `run_prompt`): adopt the
        // daemon-supplied pre-composition prompt as the label so the fake path
        // labels sessions identically to the real one.
        if !reuse_accepted_user {
            if let Some(title) = control.display_title.as_deref() {
                session.ensure_title(title);
            }
        }
        session.replace_messages(messages);
        session.model_rounds = session.model_rounds.saturating_add(1);
        session::save(&self.config_dir, &session)?;

        // The fake provider does no real inference; report zero usage. It runs
        // the real loop's transcript shape but makes no tool call, so the
        // advisor's view of it is empty.
        Ok((
            session.id,
            stdout,
            String::new(),
            TokenUsage::default(),
            "completed",
            1,
            advisor_activity::advisor_activity_view(&session.messages[turn_start..]),
        ))
    }

    // OCEAN-274: the `runtime.prompt` span — the session/history layer's slice of
    // the turn. Sits under the daemon's `turn` root span (the daemon `.instrument`s
    // the `prompt()` call) and is the parent the spawned `agent_loop` future is
    // re-attached to below, so load → run → persist all read as one turn in the
    // logs. `skip_all` because the args carry the prompt text, tools, permission
    // policy and snapshot — none of which belong in a span field; `session_id` is
    // recorded explicitly once resolved.
    #[tracing::instrument(name = "runtime.prompt", skip_all, fields(session_id = tracing::field::Empty))]
    async fn run_prompt(
        &self,
        mut req: PromptRequest,
        control: PromptControl,
        snapshot: &RuntimeState,
        reuse_accepted_user: bool,
    ) -> anyhow::Result<TurnOutcome> {
        anyhow::ensure!(!req.prompt.trim().is_empty(), "prompt cannot be empty");

        // Session label for a first-turn (the daemon-supplied pre-composition
        // prompt). Read before `control` is destructured for the toolset below so
        // the switcher label can be adopted at the first durable save.
        let display_title = control.display_title.clone();

        // `snapshot` is already the EFFECTIVE turn state: `prompt()` resolved the
        // per-turn `model_id` override (OCEAN-36) before the readiness/dispatch
        // check and handed it down here, so every downstream read (model,
        // provider routing, api_key, base_url, the thinking-strip check) sees the
        // override consistently. The runtime's global selection is never touched.

        // Resolve the effective session id up front so we can serialize on it.
        // None means "new session" — mint the id now so the lock still covers
        // the load/run/save window.
        let session_id = req.session_id.unwrap_or_else(SessionId::new_v4);
        // Now that the id is resolved (supplied or freshly minted), stamp it onto
        // the `runtime.prompt` span so every log line in this turn slice — and the
        // child `agent_loop`/`persist` spans — is attributable to one session
        // even under concurrent turns (OCEAN-274).
        tracing::Span::current().record("session_id", tracing::field::display(session_id));

        // The outer primary/fallback transaction holds the per-session lock
        // across load → run → save. Without it, two turns on the same session
        // could load the same history and the last save would silently win.

        // Strict resume-vs-create. A supplied-but-unknown session id is an error
        // by default (so a stale client id surfaces instead of silently forking
        // a fresh transcript). Creating with a specific id requires opt-in.
        let supplied = req.session_id.is_some();
        // When a REROUTED turn creates the session, the inherited pin is the
        // REQUESTED route (what selection would have run without failover),
        // not the substitute that actually ran — otherwise the fallback (≠
        // global model) reads as a pin and the session stays on it forever.
        // The requested route travels on the control (set by `prompt_inner` /
        // `run_turn_with_failover`); `control.requested_model` being set is
        // exactly the reroute signal. An ordinary creating turn, and every
        // resumed turn, keeps today's behavior: inherit the effective
        // snapshot's route / keep the stored pin untouched.
        let (mut session, created_new) =
            match session::load_resumable(&self.config_dir, session_id)? {
                Some(existing) => (existing, false),
                None if !supplied || req.create_if_missing => {
                    let fresh = match control.requested_model.clone() {
                        Some(requested) => session::Session::new_with_route(
                            session_id,
                            requested,
                            requested_provider_route(snapshot, &control),
                        ),
                        // Ordinary creation still pins the ROUTE (selection provider),
                        // never the wire model's protocol provider — a claude-code
                        // OAuth selection must persist `provider = "claude-code"`, not
                        // the Anthropic protocol id its wire model carries. This write
                        // happens BEFORE the provider call (accepted-user checkpoint),
                        // so it is the pin a pre-stream failover leaves behind.
                        None => session::Session::new_with_route(
                            session_id,
                            snapshot.model.id.clone(),
                            snapshot
                                .provider_config
                                .selection
                                .provider
                                .as_str()
                                .to_string(),
                        ),
                    };
                    (fresh, true)
                }
                None => anyhow::bail!(
                    "session not found: {session_id} (resume requires an existing session; \
                 pass create_if_missing to start a new one with this id)"
                ),
            };
        Self::initialize_admitted_route(&mut session, &control, snapshot);
        // The daemon's DurableTurnGuard already wrote this marker under the
        // session lease. This in-runtime re-mark only fills a markerless
        // legacy session (or a plain direct call) with no provenance.
        if let Some(request_id) = req.request_id {
            Self::mark_turn_started(
                &mut session,
                request_id,
                &req.prompt,
                Some(req.cwd.clone()),
                None,
                false,
                None,
                None,
            );
        }
        session.bind_workspace(Path::new(&req.cwd));

        // Record what ACTUALLY ran in the separate effective fields, and any
        // failover reroute, so `GET /v1/sessions/{id}` reports the reroute.
        // `model`/`provider` are the session's AUTHORITATIVE pin (read by
        // `SessionModelConfig::from_session` for daemon turn selection) and are
        // NEVER overwritten here — a failover substitution must stay temporary,
        // not become a durable model change. `effective_provider` carries the
        // ROUTE that ran (`snapshot.provider_config.selection.provider`, e.g.
        // "claude-code"), not the wire protocol provider of `snapshot.model`
        // (e.g. "anthropic"), so OAuth routes stay distinguishable in the
        // report. A reroute is signalled by `requested_model`/`reroute_reason`
        // being present — `requested_model` may EQUAL `model` (the pin is the
        // requested route by design), so equality is not the reroute test.
        session.effective_model = Some(snapshot.model.id.clone());
        session.effective_provider = Some(
            snapshot
                .provider_config
                .selection
                .provider
                .as_str()
                .to_string(),
        );
        session.requested_model = control.requested_model.clone();
        session.reroute_reason = control.reroute_reason.clone();

        // Surface identity (Fixes 1–3). The session remembers the surface it
        // was last steered from. Detect a switch (for example, from the desktop
        // Surface to the Chrome extension) so the agent is told. The notice names
        // flags only, so it is left out between clients that share one. From here
        // on `req.client_type` is the client the turn runs as.
        let prev_surface = session.client_type.clone();
        req.client_type = settle_client(&mut session, created_new, req.client_type.as_deref());
        let flag_now = clients::client(session.client_type.as_deref()).flag;
        let switched_from = prev_surface
            .filter(|old| old != HEADLESS_CLIENT_TYPE || !session.messages.is_empty())
            .map(|old| clients::client(Some(&old)).flag)
            .filter(|old| *old != flag_now);
        let client = clients::client(req.client_type.as_deref());
        let (client_text, client_profile) =
            client_text::load(req.client_type.as_deref(), &self.config_dir).unzip();
        let client_file = client_profile
            .as_ref()
            .is_some_and(|told| told.source == ProfileSource::File);
        session.client_profile = client_profile;
        let native_cli = snapshot.model.api == "native-cli";
        if native_cli {
            // Its requests are not measured, so the record would go stale.
            session.context = None;
        }
        let checkpoint_tools = !native_cli
            && matches!(client.harness, HarnessProfile::Tui | HarnessProfile::Acp)
            && checkpoint_tools_allowed(&control);

        // Per-turn surface flag (Fix 2): every user turn is prefixed with a
        // canonical `[FLAG]` so the agent always knows which surface this turn
        // arrived on — robust to session reuse across surfaces (the system
        // prompt alone isn't, since a resumed session can switch surfaces).
        // On a detected surface switch (Fix 3), lead with a one-line notice.
        // The session goal follows the flag: it changes between turns, so it
        // belongs in the new message, not in the cached system prompt. A replay
        // keeps the message, and the goal in it, that was already accepted.
        let goal_block = if reuse_accepted_user {
            String::new()
        } else {
            session.next_goal_block()
        };
        let user_text = {
            let flag = client.flag;
            let mut out = String::new();
            if let Some(from) = switched_from {
                out.push_str(&compose_surface_switch_notice(flag, from));
            }
            out.push_str(&format!("[{flag}] "));
            out.push_str(&goal_block);
            out.push_str(&req.prompt);
            out
        };
        // First user message of the turn: prompt text plus any attached images
        // as `Content::Image` blocks (OCEAN-115). No images → plain-text message,
        // identical to the prior `Message::user_text` path.
        if reuse_accepted_user {
            anyhow::ensure!(
                matches!(session.messages.last(), Some(Message::User { .. })),
                "fallback session is missing its accepted user turn"
            );
        } else {
            session
                .messages
                .push(build_user_message(user_text, req.images.as_deref()));
        }

        // First user turn of a fresh session names it: adopt the daemon-supplied
        // display title (the pre-composition prompt) as the session label, before
        // the first durable save so the switcher shows it immediately. Only on a
        // genuine new user turn (`reuse_accepted_user` replays an already-accepted
        // one) and only when unset, so resumes never relabel. `ensure_title` is a
        // no-op when the daemon supplied no title (direct callers), leaving the
        // read-side derivation in charge.
        if !reuse_accepted_user {
            if let Some(title) = display_title.as_deref() {
                session.ensure_title(title);
            }
        }

        // Shape provider bytes without changing row ordinals. Keep this
        // projection out of local transcripts: a temporary metadata failure
        // can shrink the replay window for one turn.
        let mut history = session.messages.clone();
        let selection = &snapshot.provider_config.selection;
        strip_unsent_thinking(&selection.provider, control.thinking_level, &mut history);
        let elided = compact_history(&mut history, snapshot.model.context_window);
        if elided > 0 {
            tracing::info!(%session_id, elided, "elided old tool results in provider context");
        }
        if should_strip_assistant_thinking(&selection.provider, &selection.model) {
            strip_assistant_thinking_content(&mut history);
        }

        // Keep the original prefix available until a successful mark activates
        // append-only history. Sessions that never mark retain the row cap.
        let preserve_original = checkpoint_tools
            || matches!(
                selection.provider,
                ProviderId::Ollama
                    | ProviderId::LlamaCpp
                    | ProviderId::OpenAiCompatible
                    | ProviderId::Mesh
            );
        let mut capped_messages = session.context_history.is_none().then(|| {
            if preserve_original {
                session.messages.clone()
            } else {
                // The strip above is for this request only: the chat keeps the
                // reasoning for the next turn that sends it back.
                let to_deepseek = selection.provider == ProviderId::DeepSeek;
                let mut saved = history.clone();
                for (row, original) in saved.iter_mut().zip(&session.messages) {
                    let Message::Assistant(answer) = original else {
                        continue;
                    };
                    if to_deepseek || answer.provider == "deepseek" {
                        *row = original.clone();
                    }
                }
                saved
            }
        });
        let rows_dropped = session.rows_dropped;
        // Keep the checkpoint in uncapped coordinates while streaming; each
        // save projects it into the retained suffix, including orphan removal.
        let accepted_user_boundary = session.durable_turn.as_mut().map(|turn| {
            *turn
                .accepted_user_boundary
                .get_or_insert(session.messages.len())
        });
        // Acceptance is durable before any provider or tool can run.
        {
            let accept_span =
                tracing::info_span!("checkpoint", kind = "accepted", messages = history.len());
            let _accept = accept_span.enter();
            if let Some(messages) = &capped_messages {
                replace_capped_session_history(
                    &mut session,
                    messages.clone(),
                    accepted_user_boundary,
                );
            }
            session.updated_ms = ocean_protocol::now_ms();
            session::save(&self.config_dir, &session)?;
        }

        // Same durable acceptance boundary as a real pre-stream refusal.
        #[cfg(test)]
        if let Some(&status) = self
            .test_dispatch_status
            .get(snapshot.provider_config.selection.provider.as_str())
        {
            return Err(TurnFailure {
                stdout: String::new(),
                stderr: String::new(),
                streamed_output: false,
                usage: TokenUsage::default(),
                model_rounds: 0,
                error: anyhow::Error::new(AgentError::Provider(
                    ocean_protocol::Error::ProviderError {
                        status,
                        body: "scripted provider failure".into(),
                    },
                )),
            }
            .into());
        }

        // Validate the complete approved set before connecting any server.
        // Refused imports leave native and built-in tools available.
        let project_cancel = control.cancel.clone().unwrap_or_default();
        let (project_tools, project_mcp_leases) = project_mcp::connect(
            &self.config_dir,
            Path::new(&req.cwd),
            &self.startup_native_mcp,
            &project_cancel,
            &control,
        )
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(error = %error, "project MCP import refused");
            (Vec::new(), Vec::new())
        });

        let PromptControl {
            permission,
            cancel,
            event_sink,
            thinking_level,
            // `model_id` and `agent_model` were already consumed above (turn_state
            // resolution); discarded here so the destructure stays exhaustive.
            model_id: _,
            agent_model: _,
            agent_fallback: _,
            exact_model: _,
            tool_allowlist,
            strict_tool_allowlist,
            agent_name,
            agent_capabilities,
            authorized_capabilities,
            memory,
            room_history,
            room_resources,
            room_mail,
            room_turn_tools,
            tools_disabled,
            hashline_edits,
            artifact_spill,
            code_intelligence,
            command_output_minimization,
            structural_edits,
            // Already consumed above (session label at the first durable save);
            // named here so the destructure stays exhaustive.
            display_title: _,
            agent_instructions,
            extra_tools,
            requested_model: _,
            requested_provider: _,
            reroute_reason: _,
            steering,
            notices,
        } = control;
        // Resolve the toolset for this turn through the capability registry —
        // built-ins plus any connected MCP/skill providers, deduped first-wins.
        // This is the seam that replaced the old hardcoded `default_tools()`.
        let tool_ctx = SessionContext {
            cwd: PathBuf::from(&req.cwd),
            session_id: Some(session_id.to_string()),
            hashline: hashline_edits,
            artifacts: artifact_spill,
            code_intelligence,
            structural_edits,
            command_output_minimization,
            context_window: Some(snapshot.model.context_window),
            // IDE01: deferred LSP diagnostics are not yet bound to a daemon
            // turn; `None` keeps every code tool's result byte-identical.
            mutation_sink: None,
        };
        let mut tools = self.capabilities.tools_for_session(&tool_ctx).await;
        if lean_tool_route(
            &snapshot.provider_config.selection,
            snapshot.model.context_window,
        ) {
            let dead = self.capabilities.unavailable_tool_names(&tool_ctx).await;
            tools.retain(|tool| !dead.contains(tool.name()));
        }
        // From here until this turn ends (finished, failed or cancelled) the
        // session's browser counts as in use; see `BrowserTurn`.
        let _browser_turn = BrowserTurn::start(self.browser.clone(), session_id.to_string());
        for tool in project_tools {
            if !tools.iter().any(|existing| existing.name() == tool.name()) {
                tools.push(tool);
            }
        }
        let local_memory = if matches!(memory, PromptMemory::Operator) && !tools_disabled {
            self.memory_factory.as_ref().and_then(|factory| {
                let scope = self.local_memory_scope(&req.cwd);
                tools.retain(|tool| !memory_tools::is_memory_tool(tool.name()));
                if scope == ocean_memory::SessionMemoryScope::Disabled {
                    return None;
                }
                tools.extend(factory.local_tools(scope.clone(), session_id));
                Some(scope)
            })
        } else {
            None
        };
        // Every name this turn assembles, collected before anything narrows it:
        // an allowlisted name absent from all of them refuses the turn.
        let mut known_tools: std::collections::HashSet<String> =
            tools.iter().map(|tool| tool.name().to_owned()).collect();
        // `tools_disabled` is a fail-closed authorization boundary. It clears
        // every registered capability and prevents folder-agent subprocess
        // capabilities from being added later.
        let mut tools = if tools_disabled {
            Vec::new()
        } else {
            // Folder-as-agent tool narrowing never widens; unknown names are
            // refused below, once every tool source has been assembled.
            narrow_tools(tools, tool_allowlist.as_deref())
        };
        // A2 — folder-as-agent capability binding. When the turn's agent declares
        // tier-1 subprocess capabilities, launch each as an `ocean-plugin`
        // subprocess and APPEND its tools (namespaced `plugin__<name>__*`, always
        // permission-gated) to this turn's toolset. Appended AFTER narrowing so an
        // agent's own declared capability tools are never filtered out by its
        // built-in `tools` allowlist — the allowlist restricts built-ins, not the
        // capabilities the agent explicitly asked for. Fail-soft: a spec that
        // can't spawn is skipped inside the builder, so a bad capability never
        // breaks the turn. No caps → the toolset is unchanged (behavior-neutral
        // for every other turn). First-wins dedup keeps built-ins unshadowable.
        if !tools_disabled {
            if let Some((agent_root, caps)) = agent_capabilities {
                let occupied_tools = tools.iter().map(|tool| tool.name().to_owned()).collect();
                let extra = build_agent_capability_providers(
                    &caps,
                    &agent_root,
                    occupied_tools,
                    &self.owned_plugins,
                )
                .await;
                if !extra.is_empty() {
                    let mut seen: std::collections::HashSet<String> =
                        tools.iter().map(|t| t.name().to_string()).collect();
                    for provider in &extra {
                        for tool in provider.tools(&tool_ctx).await {
                            let name = tool.name().to_string();
                            if seen.insert(name.clone()) {
                                tools.push(tool);
                            } else {
                                tracing::warn!(
                                    tool = %name,
                                    provider = %provider.id(),
                                    "agent capability tool name collides with an existing tool; keeping the existing one"
                                );
                            }
                        }
                    }
                }
            }
        }
        if !tools_disabled && !extra_tools.is_empty() {
            let mut seen: std::collections::HashSet<String> =
                tools.iter().map(|t| t.name().to_string()).collect();
            for tool in extra_tools {
                if seen.insert(tool.name().to_string()) {
                    tools.push(tool);
                }
            }
        }

        // Includes appended subprocess and extra tools, and must precede room
        // authority so a tool it removes is not mistaken for an unknown one.
        known_tools.extend(tools.iter().map(|tool| tool.name().to_owned()));

        // Room authority is evaluated after every provider is assembled. This
        // ordering is load-bearing: applying the snapshot before dynamic or
        // subprocess providers would let a later provider widen the turn.
        // Operator memory and admitted Room memory are mutually exclusive.
        // The reserved Room-history name and registry memory tools are removed
        // before applying ambient authority. Opaque admitted tools are appended
        // only after that intersection, and never when `without_tools()` won.
        tools = apply_admitted_room_tools(
            tools,
            authorized_capabilities.as_deref(),
            &memory,
            room_history.as_ref(),
            room_resources.as_ref(),
            room_mail.as_ref(),
            room_turn_tools.as_ref(),
            tools_disabled,
        );
        if let PromptMemory::Room(room) = &memory {
            if !tools_disabled {
                tools.extend(room.tools(session_id));
            }
        }

        if !tools_disabled {
            known_tools.extend(tools.iter().map(|tool| tool.name().to_owned()));
            // Offered by the runtime loop itself rather than assembled here.
            known_tools.insert("search_tools".to_owned());
            if checkpoint_tools {
                use ocean_runtime::context_checkpoint::{CHECKPOINT, REWIND};
                known_tools.extend([CHECKPOINT, REWIND].map(str::to_owned));
            }
            // Built-ins that only some surfaces or workspaces offer are real
            // tools: absent here, but not typos.
            known_tools.extend(TURN_GATED_TOOL_NAMES.map(str::to_owned));
            // Room-owned names this turn's room did not admit are still real.
            if !matches!(memory, PromptMemory::Operator) {
                known_tools.extend(room_owned_tool_names().map(str::to_owned));
            }
            if let Err(error) = refuse_unknown_tools(
                agent_name.as_deref(),
                [tool_allowlist.as_deref(), strict_tool_allowlist.as_deref()],
                &known_tools,
            ) {
                project_mcp::close(project_mcp_leases).await;
                return Err(error);
            }
        }

        // Final exact-name ceiling: includes extra tools and admitted Room tools,
        // so nothing appended above can escape a strict caller's captured policy.
        let tools = match apply_strict_tool_allowlist(
            tools,
            strict_tool_allowlist.as_deref(),
            tools_disabled,
        ) {
            Ok(tools) => tools,
            Err(error) => {
                project_mcp::close(project_mcp_leases).await;
                return Err(error);
            }
        };

        use system_prompt::PromptMemoryContext;
        let prompt_memory = match &memory {
            PromptMemory::Operator => match local_memory {
                Some(ocean_memory::SessionMemoryScope::Operator) => {
                    PromptMemoryContext::Operator(self.config_dir.join("memory.sqlite"))
                }
                Some(_) => PromptMemoryContext::Project,
                None => PromptMemoryContext::None,
            },
            PromptMemory::Room(_) if !tools_disabled => PromptMemoryContext::Room,
            PromptMemory::Room(_) | PromptMemory::Disabled => PromptMemoryContext::None,
        };
        let (mut system_prompt, mut rules) = system_prompt::build_turn_system_prompt(
            &req.cwd,
            client_text.as_deref(),
            &self.config_dir,
            prompt_memory,
            snapshot,
        );
        let selection = &snapshot.provider_config.selection;
        system_prompt::append_turn_model_context(&mut system_prompt, &snapshot.model, selection);
        // A retained handle is not an advertised capability when the caller
        // selected the stronger fail-closed `without_tools()` boundary.
        if room_history.is_some() && !tools_disabled {
            system_prompt::append_room_history_context(&mut system_prompt);
        }
        if room_resources.is_some() && !tools_disabled {
            system_prompt::append_room_resources_context(&mut system_prompt);
        }
        if room_mail.is_some() && !tools_disabled {
            system_prompt::append_room_mail_context(&mut system_prompt);
        }
        if let Some(instructions) = agent_instructions.as_deref() {
            system_prompt::append_folder_agent_instructions(&mut system_prompt, instructions);
            rules += instructions.len();
        }
        if client_file {
            rules += client_text.as_ref().map_or(0, String::len);
        }
        let provider = selection.provider.as_str();
        let round_timeout_secs = provider_round_timeout_secs(
            &self.settings.config.provider_round_timeout_secs,
            provider,
            &selection.model,
        );
        let mut cfg = AgentConfig::new(snapshot.model.clone(), system_prompt)
            .with_tools(tools)
            .with_tool_discovery(snapshot.provider_config.selection.provider != ProviderId::Fake)
            .with_max_turns(effective_max_turns(req.max_turns))
            .with_turn_timeout_secs(round_timeout_secs)
            .with_permission(permission)
            // Stamp the session onto every runtime AgentEvent so the daemon SSE
            // bridge can route by session natively (OCEAN-54).
            .with_session_id(session_id.to_string());
        cfg.checkpoint_tools = checkpoint_tools;
        cfg.context_history = session.context_history.clone().unwrap_or_default();
        if let Some(inbox) = steering {
            cfg = cfg.with_steering(inbox);
        }
        // Per-turn reasoning override (OCEAN-41): when the turn carries an
        // explicit `thinking_level`, apply it to *this* turn's config only. The
        // runtime's global `thinking_level` is untouched, so the next turn falls
        // back to the default unless it too overrides.
        if let Some(level) = thinking_level {
            cfg = cfg.with_thinking(level);
        }
        if native_cli {
            cfg.stream_options.native_cli_cwd = Some(PathBuf::from(&req.cwd));
            cfg.stream_options.native_cli_authorized = true;
        }
        cfg.stream_options.api_key = snapshot.api_key.clone();
        cfg.stream_options.retry_config = Some(provider_retry_config(
            &self.settings.config.provider_retry,
            provider,
            &selection.model,
            ocean_protocol::retry::retry_config(),
        ));
        cfg.stream_options.readiness_provider =
            Some(snapshot.provider_config.selection.provider.as_str().into());
        cfg.stream_options.readiness_observer = Some(readiness_observer(
            &self.config_dir,
            snapshot.provider_config.selection.provider.clone(),
        ));
        cfg.stream_options.base_url = Some(snapshot.provider_config.selection.base_url.clone());
        cfg.stream_options.hub_upstream_api = snapshot.hub_upstream_api.clone();
        cfg.stream_options.auth = auth_method_for(&snapshot.provider_config);
        cfg.stream_options.cancel = cancel;
        if let Some(account_id) = &snapshot.provider_config.account_id {
            cfg.stream_options
                .headers
                .insert("chatgpt-account-id".into(), account_id.clone());
        }

        // OCEAN-130: the keyless `fake-tool` model runs the *real* loop but with
        // a deterministic provider injected through the same seam the e2e tests
        // use. It emits one `write` tool call on the first round — tripping the
        // permission gate when gating is on — then a `done` completion. No
        // network, no key; production models never set `provider`.
        if snapshot.provider_config.selection.provider == ProviderId::Fake
            && snapshot.model.id == ocean_runtime::FAKE_TOOL_MODEL
        {
            cfg = cfg.with_provider(std::sync::Arc::new(ocean_runtime::FakeToolProvider::new()));
        }
        // OCEAN-150: the keyless `fake-surface` model scripts one `surface_patch`
        // tool call through the same seam, so the daemon SurfacePatch SSE bridge
        // can be live-tested over HTTP with no key.
        if snapshot.provider_config.selection.provider == ProviderId::Fake
            && snapshot.model.id == ocean_runtime::FAKE_SURFACE_MODEL
        {
            cfg = cfg.with_provider(std::sync::Arc::new(
                ocean_runtime::FakeToolProvider::surface(),
            ));
        }
        #[cfg(any(test, feature = "test-observe"))]
        if let Some(provider) = self.test_turn_provider.as_ref() {
            cfg = cfg.with_provider(provider.0.clone());
        }

        let (tx, mut rx) = mpsc::unbounded_channel();
        // Several logins for this provider: wrap the route so a refused login
        // hands the same request to the next one. The pool holds only
        // a weak sender, so the event channel still closes with the loop.
        if cfg.provider.is_none()
            && snapshot.model.api != "native-cli"
            && snapshot.provider_config.hub.is_none()
        {
            let provider = &snapshot.provider_config.selection.provider;
            let accounts = ocean_providers::provider_accounts(&self.turn_env(), provider);
            if let Some(pool) = account_pool::AccountPoolProvider::for_turn(
                provider.as_str(),
                accounts,
                account_pool::shared_cooldowns(),
                Some(tx.downgrade()),
                Some(session_id.to_string()),
            ) {
                cfg = cfg.with_provider(std::sync::Arc::new(pool));
            }
        }
        // Parent-side durable transcript. The runtime sends only completed-round
        // deltas; keeping the valid prefix here avoids cloning the full history
        // on every browser/tool round.
        // Everything past this index was produced by this turn.
        let turn_start = history.len();
        let cfg_cloned = cfg.clone();
        // The agent loop runs on its own task, so the turn's span context does NOT
        // propagate automatically — a freshly spawned task starts with no parent
        // span. Re-attach the current `runtime.prompt` span (OCEAN-274) so the
        // `agent_loop` span (and its `round`/`provider_stream`/`tool_exec`
        // children) nest under this turn instead of detaching into a rootless tree.
        // Abort the loop if this parent future is dropped (for example when a
        // synchronous HTTP client disconnects). A bare JoinHandle detaches on
        // drop, allowing ghost tools to keep running after the session lock and
        // persistence owner disappear.
        let handle = AbortOnDropJoinHandle::new(tokio::spawn(
            async move { run_agent_with_history(&cfg_cloned, history, Some(tx)).await }
                .instrument(tracing::Span::current()),
        ));

        let mut stdout = String::new();
        let mut stderr = String::new();
        // Failover safety boundary (OCEAN-275). The agent loop emits control
        // events (`AgentStart`/`TurnStart`) *before* it connects to the provider;
        // those are not observable side effects. The moment ANY content or tool
        // event flows — assistant text/thinking, a tool execution, a permission
        // outcome — the turn has begun producing real, possibly side-effecting
        // output. We flip `streamed_output` on exactly those events so the caller
        // (`prompt()`) can tell a pre-stream connect-failure (safe to fail over)
        // from a mid-stream failure (UNSAFE — failing over would re-run the model
        // and replay tool side effects). On a connect-failure the loop sees only
        // control events, so this stays `false` and failover is allowed.
        let mut streamed_output = false;
        let mut round_output_start = (0, 0);
        let mut native_usage = None;
        let base_model_rounds = session.model_rounds;
        let mut completed_model_rounds: u32 = 0;
        while let Some(ev) = turn_hooks::next_event(notices.as_ref(), &mut rx).await {
            if let Some(sink) = event_sink.as_ref() {
                let _ = sink.send(ev.clone());
            }
            match ev {
                AgentEvent::RequestMeasured { request, .. } => {
                    session.context =
                        Some(context_record::measured(&request, rules, &snapshot.model));
                }
                AgentEvent::NativeUsage { usage, .. } => native_usage = Some(usage),
                AgentEvent::TurnStart { .. } => {
                    native_usage = None;
                    round_output_start = (stdout.len(), stderr.len());
                }
                AgentEvent::ProviderRetrying {
                    scope: ocean_runtime::types::RetryScope::Round,
                    ..
                } => {
                    stdout.truncate(round_output_start.0);
                    stderr.truncate(round_output_start.1);
                }
                AgentEvent::TextDelta { delta, .. } => {
                    streamed_output = true;
                    stdout.push_str(&delta)
                }
                AgentEvent::ThinkingDelta { delta, .. } => {
                    streamed_output = true;
                    stderr.push_str("thinking: ");
                    stderr.push_str(&delta);
                    stderr.push('\n');
                }
                AgentEvent::AssistantMessage { .. } if !stdout.ends_with('\n') => {
                    streamed_output = true;
                    completed_model_rounds = completed_model_rounds.saturating_add(1);
                    stdout.push('\n');
                }
                AgentEvent::AssistantMessage { .. } => {
                    streamed_output = true;
                    completed_model_rounds = completed_model_rounds.saturating_add(1);
                }
                AgentEvent::ToolExecutionStart {
                    tool_name, args, ..
                } => {
                    streamed_output = true;
                    stderr.push_str(&format!("→ {tool_name}({args})\n"));
                }
                AgentEvent::ToolExecutionEnd {
                    tool_name,
                    is_error,
                    ..
                } => {
                    streamed_output = true;
                    stderr.push_str(&format!(
                        "← {tool_name} {}\n",
                        if is_error { "error" } else { "ok" }
                    ));
                }
                AgentEvent::PermissionDenied {
                    tool_name, reason, ..
                } => {
                    streamed_output = true;
                    stderr.push_str(&format!("✗ permission denied for {tool_name}: {reason}\n"));
                }
                AgentEvent::TurnCheckpoint {
                    messages,
                    context_change,
                    ..
                } => {
                    // Completed-round usage is now in the checkpoint, not pending.
                    native_usage = None;
                    // A checkpoint is emitted only after the runtime has paired
                    // assistant tool calls with all results in provider-valid
                    // order. Persist that valid prefix immediately, matching
                    // stock Pi's message-end durability without ever saving an
                    // orphan tool call.
                    use ocean_runtime::context_checkpoint::ContextChange;
                    if let Some(change) = context_change {
                        let history = session.context_history.get_or_insert_with(Default::default);
                        if let ContextChange::Rewound(rewind) = change {
                            history.record_rewind(rewind);
                        }
                        if let Some(prefix) = capped_messages.take() {
                            session.messages = prefix;
                            session.rows_dropped = rows_dropped;
                            if let Some(turn) = session.durable_turn.as_mut() {
                                turn.accepted_user_boundary = accepted_user_boundary;
                            }
                        }
                    }
                    session.edits.add(&messages, Path::new(&req.cwd));
                    if let Some(capped) = &mut capped_messages {
                        capped.extend(messages);
                        replace_capped_session_history(
                            &mut session,
                            capped.clone(),
                            accepted_user_boundary,
                        );
                    } else {
                        session.messages.extend(messages);
                    }
                    session.model_rounds = base_model_rounds.saturating_add(completed_model_rounds);
                    let checkpoint_span =
                        tracing::info_span!("checkpoint", messages = session.messages.len());
                    let _checkpoint = checkpoint_span.enter();
                    session.updated_ms = ocean_protocol::now_ms();
                    if let Err(error) = session::save(&self.config_dir, &session) {
                        project_mcp::close(project_mcp_leases).await;
                        return Err(error);
                    }
                }
                _ => {}
            }
        }

        let joined = handle.join().await;
        project_mcp::close(project_mcp_leases).await;
        let run = match joined.context("agent task join failed")? {
            Ok(run) => run,
            // The agent loop failed. Carry the `streamed_output` flag out so the
            // caller can decide whether failover is safe (only when nothing
            // streamed). We do NOT save the session here — a failed turn commits
            // no transcript, so a fallback retry starts from the same clean
            // history with no partial/duplicated state.
            Err(e) => {
                let mut usage_messages =
                    capped_messages.as_deref().unwrap_or(&session.messages)[turn_start..].to_vec();
                if let Some(usage) = native_usage {
                    usage_messages.push(Message::Assistant(ocean_protocol::AssistantMessage {
                        usage,
                        content: vec![],
                        api: "native-cli".into(),
                        provider: snapshot.model.provider.clone(),
                        model: snapshot.model.id.clone(),
                        stop_reason: ocean_protocol::StopReason::Error,
                        error_message: None,
                        timestamp: ocean_protocol::now_ms(),
                    }));
                }
                return Err(TurnFailure {
                    stdout,
                    stderr,
                    streamed_output,
                    // Box as anyhow so the failover classifier can downcast back
                    // to the concrete `AgentError`/protocol cause.
                    error: anyhow::Error::new(e),
                    usage: usage_of_completed_rounds(
                        &usage_messages,
                        snapshot.model.context_window,
                    ),
                    model_rounds: completed_model_rounds,
                }
                .into());
            }
        };
        // The terminal round has already been persisted through TurnCheckpoint.
        debug_assert_eq!(
            capped_messages
                .as_deref()
                .unwrap_or(&session.messages)
                .len(),
            run.messages.len()
        );

        if stdout.trim().is_empty() {
            stdout = last_assistant_text(&run.messages).unwrap_or_default();
            if !stdout.ends_with('\n') && !stdout.is_empty() {
                stdout.push('\n');
            }
        }
        if run.stopped_at_turn_limit {
            stderr.push_str(if run.stop_reason == "repeat" {
                "stopped after repeating the same step\n"
            } else {
                "stopped at max turns\n"
            });
        }

        let usage = TokenUsage {
            input: run.usage.input,
            output: run.usage.output,
            cache_read: run.usage.cache_read,
            cache_write: run.usage.cache_write,
            total_tokens: run.usage.total_tokens,
            context_tokens: run.context_tokens,
            context_window: u64::from(snapshot.model.context_window),
            // A turn stopped at its limit ends on a tool round: the results
            // and the stand-in reply were saved after the measured request.
            context_is_floor: run.stopped_at_turn_limit,
        };

        // Bounded view of the tool calls this turn made, for the daemon's
        // post-turn advisor observer (OMP/AD01). Projected from the rows the
        // turn added to its own transcript (from `turn_start`, so no earlier
        // turn leaks in) after the final round was checkpointed. Both forms of
        // the turn's durable transcript carry the same tool calls.
        let activity = match &capped_messages {
            Some(capped) => advisor_activity::advisor_activity_view(&capped[turn_start..]),
            None => advisor_activity::advisor_activity_view(&session.messages[turn_start..]),
        };
        debug_assert_eq!(completed_model_rounds, run.model_rounds);
        Ok((
            session.id,
            stdout,
            stderr,
            usage,
            run.stop_reason,
            run.model_rounds,
            activity,
        ))
    }
}

/// What one completed provider attempt hands back to [`AgentRuntime::prompt`]:
/// the response fields plus the bounded, read-only view of the tool calls the
/// attempt itself made (OMP/AD01).
type TurnOutcome = (
    SessionId,
    String,
    String,
    TokenUsage,
    &'static str,
    u32,
    advisor_activity::AdvisorActivityView,
);

/// A failed turn, carrying whether the provider had begun streaming output when
/// it failed (OCEAN-275).
///
/// `run_prompt` wraps its underlying `anyhow::Error` in this so the failover
/// decision in [`AgentRuntime::prompt`] can recover the `streamed_output` flag by
/// downcast. The flag is the mid-stream-safety gate: failover is only ever
/// attempted when `streamed_output == false` (a pre-stream connect-failure), so a
/// turn that already emitted assistant text or ran a tool is NEVER replayed
/// against a second provider. `Display`/`source` delegate to the inner error, so
/// the user-facing message and `downcast_ref::<AgentError>()` (the existing 408
/// timeout mapping) keep working unchanged.
/// Tokio detaches a spawned task when its `JoinHandle` is dropped. Agent turns
/// cannot use that default: the parent owns the session lock and persistence,
/// so a detached child could keep executing side-effecting tools with no owner
/// left to save or finalize it. This wrapper aborts unless explicitly joined.
struct AbortOnDropJoinHandle<T> {
    handle: Option<tokio::task::JoinHandle<T>>,
}

impl<T> AbortOnDropJoinHandle<T> {
    fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self {
            handle: Some(handle),
        }
    }

    async fn join(mut self) -> Result<T, tokio::task::JoinError> {
        self.handle
            .take()
            .expect("abort-on-drop handle joined at most once")
            .await
    }
}

impl<T> Drop for AbortOnDropJoinHandle<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

#[derive(Debug)]
struct TurnFailure {
    stdout: String,
    stderr: String,
    streamed_output: bool,
    error: anyhow::Error,
    /// What the provider reported for the rounds that completed before the
    /// failure. Those rounds were billed and checkpointed, so a failed,
    /// cancelled or timed-out turn must not report zero.
    usage: TokenUsage,
    model_rounds: u32,
}

/// Fold a stop-hook continuation's usage into the turn it extends. Counters
/// sum; context occupancy is a measurement of the latest provider request, and
/// the continuation ran last, so its measurement replaces the earlier one.
fn add_continuation_usage(usage: &mut TokenUsage, continuation: &TokenUsage) {
    usage.input += continuation.input;
    usage.output += continuation.output;
    usage.cache_read += continuation.cache_read;
    usage.cache_write += continuation.cache_write;
    // Zero means an authoritative provider total was unavailable. A partial
    // continuation sum must not turn that unknown into a known footprint.
    if usage.total_tokens == 0 || continuation.total_tokens == 0 {
        usage.total_tokens = 0;
    } else {
        usage.total_tokens += continuation.total_tokens;
    }
    if continuation.context_tokens > 0 {
        usage.context_tokens = continuation.context_tokens;
        usage.context_window = continuation.context_window;
        usage.context_is_floor = continuation.context_is_floor;
    }
}

/// Usage for the provider rounds recorded in `messages`, read from the usage
/// each checkpointed assistant message carries. `context_tokens` is the last
/// request a provider measured. Tool results checkpointed after that request
/// are not in it, so on a failed turn it is a floor for the saved transcript,
/// not its size.
fn usage_of_completed_rounds(messages: &[Message], context_window: u32) -> TokenUsage {
    let mut usage = TokenUsage::default();
    let mut total_tokens_complete = true;
    for message in messages {
        let Message::Assistant(assistant) = message else {
            continue;
        };
        usage.input += assistant.usage.input;
        usage.output += assistant.usage.output;
        usage.cache_read += assistant.usage.cache_read;
        usage.cache_write += assistant.usage.cache_write;
        if assistant.usage.total_tokens == 0 {
            total_tokens_complete = false;
        }
        if total_tokens_complete {
            usage.total_tokens += assistant.usage.total_tokens;
        } else {
            usage.total_tokens = 0;
        }
        if assistant.usage.total_tokens > 0 {
            usage.context_tokens = assistant.usage.total_tokens;
        }
    }
    if usage.context_tokens > 0 {
        usage.context_window = u64::from(context_window);
        // These rounds belong to a turn that went on to fail.
        usage.context_is_floor = true;
    }
    usage
}

impl std::fmt::Display for TurnFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.error, f)
    }
}

impl std::error::Error for TurnFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.error.source()
    }
}

/// Classify whether a failed turn is eligible for provider failover (OCEAN-275).
///
/// Two conditions, both required:
/// 1. **Nothing streamed.** A turn that already emitted content or a tool event
///    must not be retried on another provider (it would replay side effects).
///    A bare `anyhow::Error` that isn't a [`TurnFailure`] is treated as
///    "streamed/unknown" → not eligible, the conservative default.
/// 2. **Availability error.** The underlying failure must be transient/
///    availability (connect/timeout, 429, 5xx, a spent quota or balance, a
///    model outside the plan, missing credential, or an exhausted-retry
///    wrapping one of those) — not a user/content error that would fail
///    identically on any provider.
///
/// Returns `None` when not eligible, otherwise `Some(())` (the caller already
/// holds the context it needs to pick the alternate).
fn failover_eligible(err: &anyhow::Error) -> bool {
    // Must be a TurnFailure that did not stream — otherwise mid-stream/unknown.
    let Some(turn) = err.downcast_ref::<TurnFailure>() else {
        return false;
    };
    if turn.streamed_output {
        return false;
    }
    // The wrapped error must be an availability/transient one. The chain is
    // anyhow(TurnFailure) → anyhow(inner) → AgentError → ocean_protocol::Error.
    // Recover the protocol error: AgentError::Provider holds it; otherwise the
    // failure isn't a provider-availability problem (e.g. a join error).
    match turn.error.downcast_ref::<AgentError>() {
        Some(AgentError::Provider(perr)) => perr.is_retryable_availability(),
        Some(
            AgentError::Timeout { .. }
            | AgentError::NativeTimeout { .. }
            | AgentError::IdleTimeout { .. },
        ) => true,
        _ => false,
    }
}

/// A fixed, typed reason string for a provider reroute — never the underlying
/// error's display, which can carry the upstream response body (and any
/// sensitive data near its start) into durable session storage.
fn reroute_reason_for(err: &anyhow::Error) -> &'static str {
    fn classify(e: &ocean_protocol::Error) -> &'static str {
        use ocean_protocol::{Error, FailureClass};
        let e = e.root();
        if e.is_local_unavailable() {
            return "local model busy";
        }
        match e.failure().class {
            FailureClass::RateLimited => "rate limited",
            FailureClass::QuotaSpent => "usage limit reached",
            FailureClass::NoBalance => "no balance",
            FailureClass::ModelUnavailable => "model unavailable",
            FailureClass::Overloaded => "server error",
            FailureClass::Interrupted | FailureClass::Unreachable => "connection failed",
            FailureClass::Cancelled => "cancelled",
            FailureClass::LoginRejected | FailureClass::Declined | FailureClass::BadRequest => {
                "provider error"
            }
            FailureClass::Other => match e {
                Error::ProviderError { .. } => "provider error",
                Error::MissingApiKey(_) => "missing credential",
                Error::Io(_) => "connection failed",
                Error::InvalidResponse(_) | Error::Json(_) => "invalid response",
                _ => "provider unavailable",
            },
        }
    }
    let Some(turn) = err.downcast_ref::<TurnFailure>() else {
        return "provider unavailable";
    };
    match turn.error.downcast_ref::<AgentError>() {
        Some(AgentError::Provider(pe)) => classify(pe),
        Some(
            AgentError::Timeout { .. }
            | AgentError::NativeTimeout { .. }
            | AgentError::IdleTimeout { .. },
        ) => "timed out",
        _ => "provider unavailable",
    }
}

/// Only an observed 401/403 refuses service; retry wrappers preserve the cause.
/// Availability, request and cancellation errors carry no credential evidence.
fn auth_rejection_status(error: &anyhow::Error) -> Option<u16> {
    fn status(error: &ocean_protocol::Error) -> Option<u16> {
        match error {
            ocean_protocol::Error::ProviderError { status, .. }
                if *status == 401 || *status == 403 =>
            {
                Some(*status)
            }
            ocean_protocol::Error::RetryExhausted { source, .. } => status(source),
            _ => None,
        }
    }
    let inner = error
        .downcast_ref::<TurnFailure>()
        .map_or(error, |turn| &turn.error);
    match inner.downcast_ref::<AgentError>() {
        Some(AgentError::Provider(error)) => status(error),
        _ => None,
    }
}

/// Strip the internal [`TurnFailure`] wrapper, returning the underlying
/// `anyhow::Error` (the one carrying the `AgentError`/protocol cause).
///
/// `prompt`'s error handling — the 408 timeout `downcast_ref::<AgentError>()` and
/// the `Display` shown to the caller — expects the original error, not the
/// failover-bookkeeping wrapper. A non-`TurnFailure` error passes through.
#[cfg(test)]
fn unwrap_turn_failure(err: anyhow::Error) -> anyhow::Error {
    take_turn_failure(err, &mut FailedTurnOutput::default())
}

#[derive(Default)]
struct FailedTurnOutput {
    session_id: Option<SessionId>,
    stdout: String,
    stderr: String,
    usage: TokenUsage,
    model_rounds: u32,
}

fn take_turn_failure(err: anyhow::Error, output: &mut FailedTurnOutput) -> anyhow::Error {
    match err.downcast::<TurnFailure>() {
        Ok(turn) => {
            output.stdout = turn.stdout;
            output.stderr = turn.stderr;
            output.usage = turn.usage;
            output.model_rounds = turn.model_rounds;
            turn.error
        }
        Err(other) => other,
    }
}

fn prompt_error_status(error: &anyhow::Error) -> (i32, &'static str) {
    match error.downcast_ref::<AgentError>() {
        Some(AgentError::Cancelled) => (1, "cancelled"),
        Some(AgentError::MaxTurns(_)) => (1, "max_turns"),
        Some(AgentError::Timeout { .. } | AgentError::NativeTimeout { .. }) => {
            (408, "provider_round_timeout")
        }
        Some(AgentError::IdleTimeout { .. }) => (408, "provider_round_idle_timeout"),
        Some(AgentError::Tool { .. }) => (1, "tool_error"),
        Some(AgentError::Provider(error)) => {
            // The retry wrapper retains the last upstream error. Keep its
            // status in the terminal response and the session classification.
            let mut cause = error;
            while let ocean_protocol::Error::RetryExhausted { source, .. } = cause {
                cause = source;
            }
            match cause {
                ocean_protocol::Error::ProviderError { status, .. } => {
                    (i32::from(*status), "provider_rejected")
                }
                _ => (1, "provider_error"),
            }
        }
        _ => (1, "runtime_error"),
    }
}

/// Per-provider-round timeout with the historical environment alias as fallback.
fn provider_round_timeout_secs(
    configured: &HashMap<String, std::num::NonZeroU32>,
    provider: &str,
    model: &str,
) -> Option<u32> {
    configured
        .get(&format!("{provider}/{model}"))
        .or_else(|| configured.get(provider))
        .map(|secs| secs.get())
        .or_else(turn_timeout_secs_from_env)
}

fn provider_retry_config(
    configured: &HashMap<String, config::ProviderRetryConfig>,
    provider: &str,
    model: &str,
    fallback: &ocean_protocol::retry::RetryConfig,
) -> ocean_protocol::retry::RetryConfig {
    let exact_key = format!("{provider}/{model}");
    let exact = configured.get(&exact_key);
    let provider = configured.get(provider);
    if exact.is_none() && provider.is_none() {
        return fallback.clone();
    }
    let max_attempts = exact
        .and_then(|config| config.max_attempts)
        .or_else(|| provider.and_then(|config| config.max_attempts))
        .map(|value| value.clamp(1, u32::MAX as u64) as u32)
        .unwrap_or(fallback.max_attempts);
    let base_delay = exact
        .and_then(|config| config.base_backoff_ms)
        .or_else(|| provider.and_then(|config| config.base_backoff_ms))
        .map(std::time::Duration::from_millis)
        .unwrap_or(fallback.base_delay);
    let max_delay = exact
        .and_then(|config| config.max_backoff_ms)
        .or_else(|| provider.and_then(|config| config.max_backoff_ms))
        .map(std::time::Duration::from_millis)
        .unwrap_or(fallback.max_delay)
        .max(base_delay);
    ocean_protocol::retry::RetryConfig {
        max_attempts,
        base_delay,
        max_delay,
    }
}

fn turn_timeout_secs_from_env() -> Option<u32> {
    positive_env_u32("OCEAN_PROVIDER_ROUND_TIMEOUT_SECS")
        .or_else(|| positive_env_u32("OCEAN_TURN_TIMEOUT_SECS"))
}

fn positive_env_u32(name: &str) -> Option<u32> {
    std::env::var(name)
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
        .filter(|value| *value > 0)
}

/// Below this many tokens of context, tools that cannot work are left out.
const LEAN_TOOL_CONTEXT_WINDOW: u32 = 65_536;

/// Whether a turn on this route should not spend its room on tools that cannot
/// work right now: anything served locally, and small-context hosted models.
fn lean_tool_route(selection: &ocean_providers::ModelSelection, context_window: u32) -> bool {
    ocean_providers::is_local_selection(selection) || context_window < LEAN_TOOL_CONTEXT_WINDOW
}

fn effective_max_turns(requested: Option<u32>) -> u32 {
    requested
        .filter(|&n| n > 0)
        .or_else(|| positive_env_u32("OCEAN_AGENT_MAX_TURNS"))
        .unwrap_or(AgentConfig::DEFAULT_MAX_TURNS)
}

#[derive(Clone, Debug)]
enum PromptMemory {
    Operator,
    Disabled,
    Room(AdmittedRoomMemory),
}

#[derive(Clone)]
pub struct PromptControl {
    pub permission: Arc<dyn PermissionPolicy>,
    pub cancel: Option<CancellationToken>,
    /// Optional sink that receives raw `AgentEvent`s as the run progresses.
    /// The daemon uses this to push real-time deltas onto its broadcast bus
    /// so SSE consumers (TUI/CLI) can render text as it streams.
    pub event_sink: Option<mpsc::UnboundedSender<AgentEvent>>,
    /// Per-turn reasoning effort override. When `Some`, it is applied to *this
    /// turn's* `AgentConfig` only — the runtime's global `thinking_level` is
    /// never mutated. `None` leaves the global default in force.
    pub thinking_level: Option<ocean_protocol::ThinkingLevel>,
    /// Per-turn model override (OCEAN-36). When `Some`, *this turn only* is
    /// driven by the given model alias — the runtime's global model selection
    /// is never mutated. This lets independent client windows (e.g. two
    /// Zed/ACP sessions) each pin their own model without racing each other
    /// through the global `set_model` swap. `None` uses the global model.
    pub model_id: Option<String>,
    /// Per-turn tool allowlist (folder-as-agent). When `Some` and non-empty, the
    /// turn's toolset is narrowed to tools whose `name()` is in the list — a
    /// named agent's declared `agent.toml` `tools`. `None` (every non-folder
    /// turn) leaves the full registry toolset in force. A name no tool source of
    /// the turn provides refuses the turn; it never widens.
    pub tool_allowlist: Option<Vec<String>>,
    /// Optional exact tool ceiling captured by daemon strict named-agent admission.
    /// Unlike the legacy allowlist, empty or zero-match policies fail closed.
    strict_tool_allowlist: Option<Vec<String>>,
    /// Named agent whose allowlist this is, for the unknown-tool refusal.
    agent_name: Option<String>,
    /// Per-turn model declared by a folder-as-agent (`agent.toml` `model`). Used
    /// ONLY when `model_id` (an explicit per-request override) is unset. Unlike
    /// `model_id` it can fail soft to the global model when the agent
    /// has no fallback policy. `None` = no agent model.
    pub agent_model: Option<String>,
    agent_fallback: Option<agentdir::ModelFallback>,
    /// The caller asked for this model or a failure, never another provider.
    exact_model: bool,
    /// A folder-as-agent's declared tier-1 subprocess capabilities plus the agent
    /// folder they resolve relative to (A2 capability binding). When `Some`, the
    /// turn launches each spec as an `ocean-plugin` subprocess and merges its
    /// tools into this turn's registry alongside the built-ins. `None` (every
    /// non-folder turn, and every data-only agent) leaves the process registry
    /// unchanged. Fail-soft: a spec that can't spawn is warned and skipped, never
    /// breaking the turn.
    pub agent_capabilities: Option<(PathBuf, Vec<agentdir::SubprocessCapability>)>,
    /// Immutable authorization snapshot computed by the daemon at admission: a
    /// room's grant, or the `capabilities` of a named agent. `None` = no limit;
    /// `Some`, including an empty vector, is a security boundary applied after
    /// every built-in/dynamic provider has been assembled so no later provider
    /// can widen the turn.
    pub authorized_capabilities: Option<Vec<String>>,
    /// Exact memory authority for this turn. Private and mutually exclusive so
    /// no caller can combine operator-global and Room memory tools.
    memory: PromptMemory,
    /// Opaque durable Room-history authority. `None` for ordinary,
    /// invocation-only, and recent-context turns. Its fixed scoped tool is
    /// appended only after the ambient capability intersection.
    room_history: Option<AdmittedRoomHistory>,
    /// Opaque contributed-folder authority (Rooms Phase 2d). `None` when the
    /// room has no grant that admits this agent. Its two reserved tools are
    /// appended only after the ambient capability intersection.
    room_resources: Option<AdmittedRoomResources>,
    /// Opaque read-only mailbox authority (issue #553). `None` unless this
    /// Room agent is bound to a mailbox. Its three reserved read tools are
    /// appended only after the ambient capability intersection.
    room_mail: Option<AdmittedRoomMail>,
    room_turn_tools: Option<AdmittedRoomTurnTools>,
    /// Fail-closed per-turn control that suppresses every tool source, including
    /// dynamically registered and folder-agent subprocess capabilities.
    pub tools_disabled: bool,
    /// Hashline-edit harness capability for this turn (W1 / harness profiles).
    /// When true the turn's `read` tags output + records snapshots and a
    /// `hashline_edit` tool is offered. Set by the daemon from the surface's
    /// daemon's effective `HarnessProfile`; `false` for web/voice and every
    /// direct legacy caller (defaults off in `PromptControl::new`).
    pub hashline_edits: bool,
    /// Artifact-spill harness capability for this turn (W3 / harness profiles).
    /// When true, oversized tool output is truncated for the model with a notice
    /// and the full output is spilled to the session artifact store (readable via
    /// `read artifact://<id>`). Set by the daemon from the surface's
    /// daemon's effective `HarnessProfile`; `false` for voice and every direct
    /// legacy caller, while TUI/ACP/CLI/web daemon turns enable it (defaults off
    /// in `PromptControl::new`).
    pub artifact_spill: bool,
    /// When true, the `lsp` code-intelligence tool is offered for workspaces
    /// with a ready language server. Set by the daemon from the surface's
    /// effective `HarnessProfile`; `false` for voice, whose replies are spoken
    /// and cannot carry definitions/references/diagnostics (TASK-26). Defaults
    /// TRUE in `PromptControl::new` so direct/legacy callers keep today's
    /// behavior unchanged.
    pub code_intelligence: bool,
    /// Minimizer M2c command-output-minimization capability for this turn.
    /// When true together with `artifact_spill` and a bound session, built-in
    /// `bash` offers explicitly tokenized `argv` mode and eligible command
    /// results receive a provider-only minimized projection with a turn-pinned
    /// `read artifact://<id>` recovery footer while live events, checkpoints,
    /// and saved session history retain raw tool output. Set by the daemon
    /// from the effective `HarnessProfile`; defaults off in
    /// `PromptControl::new`.
    pub command_output_minimization: bool,
    /// Daemon opt-in for clients that show exact structural edit previews.
    structural_edits: bool,
    /// Human-facing session label for the first-turn case: the ORIGINAL user
    /// prompt, captured by the daemon BEFORE any prompt composition (room /
    /// operator guidance, folder-as-agent instructions, the Longhouse advisory,
    /// browser context, the surface flag). The runtime stores it as the session
    /// `title` on the first user turn so the switcher label is the user's own
    /// words, not the injected prefix — the persisted first message still carries
    /// the fully-composed prompt the model saw. `None` for direct callers that
    /// don't set it; the read side then derives and cleans the label from the
    /// first user message. Set via [`PromptControl::with_display_title`].
    pub display_title: Option<String>,
    /// A folder-as-agent's resolved `instructions.md`, delivered as SYSTEM-level
    /// context for this turn (framed by the same `[folder-agent instructions]`
    /// sentinels the daemon used to prepend to the user message). The system
    /// prompt is rebuilt for every turn, so the rules are in force on the first
    /// turn of every session, after a rollover to a fresh session and after
    /// compaction, and an edited file reaches the next turn; but they are never
    /// copied into the persisted transcript, so a long session no longer carries
    /// one copy per user message. `None` for every non-agent turn. Set via
    /// [`PromptControl::with_agent_instructions`].
    pub agent_instructions: Option<String>,
    /// Daemon-built tools bound to this turn's own context (team-platform P4:
    /// a room turn's `room_post_update` / `room_ask`). Appended after allowlist
    /// narrowing and folder-agent capabilities; never shadows an existing
    /// tool, and suppressed by `tools_disabled`. Empty for every other turn.
    pub extra_tools: Vec<SharedTool>,
    /// Model the operator originally requested when failover rerouted this turn
    /// to an alternate, plus the clamped reason. `None` for ordinary turns; set
    /// by `prompt_inner` (selection-time) or `run_turn_with_failover`
    /// (pre-stream) and persisted on the session.
    pub requested_model: Option<String>,
    /// Provider of the REQUESTED route (`requested_model`'s provider), set
    /// alongside `requested_model` when failover reroutes. The runtime keeps
    /// only the fallback's `ProviderConfig` after the reroute decision, so the
    /// requested route's provider travels here — used to pin a
    /// reroute-created session to the requested ROUTE, not the substitute.
    pub requested_provider: Option<String>,
    pub reroute_reason: Option<String>,
    /// Mid-turn steering inbox for this operator turn (see
    /// `ocean_runtime::AgentConfig::steering`). The daemon owns it: it creates
    /// one per turn, registers it for its steer route, and closes it when the
    /// turn ends. One inbox serves every attempt of the turn, so a pre-stream
    /// failover retry delivers what the failed attempt never could. `None`
    /// for every turn that cannot be steered (rooms, subagents, direct calls).
    pub steering: Option<Arc<ocean_runtime::SteeringInbox>>,
    /// Tells the `Notification` hooks when this turn needs a person. `None` for
    /// direct callers.
    notices: Option<TurnNotices>,
}

fn checkpoint_tools_allowed(control: &PromptControl) -> bool {
    use ocean_runtime::context_checkpoint::{CHECKPOINT, REWIND};
    !control.tools_disabled
        && matches!(control.memory, PromptMemory::Operator)
        && control
            .authorized_capabilities
            .as_deref()
            .is_none_or(|limit| {
                [CHECKPOINT, REWIND]
                    .iter()
                    .all(|name| capability_authorizes_tool(limit, name))
            })
        && control.room_history.is_none()
        && control.room_resources.is_none()
        && control.room_mail.is_none()
        && control.room_turn_tools.is_none()
        && [
            control.tool_allowlist.as_deref(),
            control.strict_tool_allowlist.as_deref(),
        ]
        .into_iter()
        .flatten()
        .all(|names| {
            [CHECKPOINT, REWIND]
                .iter()
                .all(|name| names.iter().any(|n| n == name))
        })
}

/// Narrow a turn's toolset to `allowlist` (folder-as-agent tool restriction).
/// Keeps the tools whose `name()` is in the list, possibly none: it never
/// widens. `None` or an empty list means no narrowing. Unknown names are
/// refused by [`refuse_unknown_tools`].
fn narrow_tools(mut tools: Vec<SharedTool>, allowlist: Option<&[String]>) -> Vec<SharedTool> {
    if let Some(allow) = allowlist.filter(|allow| !allow.is_empty()) {
        tools.retain(|tool| allow.iter().any(|name| name == tool.name()));
    }
    tools
}

/// Built-in tools a turn offers only under its harness profile or workspace.
const TURN_GATED_TOOL_NAMES: [&str; 5] = [
    "lsp",
    "hashline_edit",
    "ast_grep",
    "ast_edit",
    "ast_edit_apply",
];

/// Refuse a turn whose tool list names anything outside `known`.
fn refuse_unknown_tools(
    agent: Option<&str>,
    allowlists: [Option<&[String]>; 2],
    known: &std::collections::HashSet<String>,
) -> anyhow::Result<()> {
    let unknown: std::collections::BTreeSet<&String> = allowlists
        .into_iter()
        .flatten()
        .flatten()
        .filter(|name| !known.contains(*name))
        .collect();
    anyhow::ensure!(
        unknown.is_empty(),
        "unknown_agent_tools: agent {:?} names unknown or unavailable tool(s) {:?}",
        agent.unwrap_or("unnamed"),
        unknown
    );
    Ok(())
}

/// Strict named-agent policy is separate from the legacy narrowing: a list
/// that leaves no tool at all also refuses.
fn apply_strict_tool_allowlist(
    mut tools: Vec<SharedTool>,
    allowlist: Option<&[String]>,
    tools_disabled: bool,
) -> anyhow::Result<Vec<SharedTool>> {
    if tools_disabled {
        return Ok(Vec::new());
    }
    if let Some(allowlist) = allowlist {
        tools.retain(|tool| allowlist.iter().any(|name| name == tool.name()));
        anyhow::ensure!(!tools.is_empty(), "required_named_agent_tools_unavailable");
    }
    Ok(tools)
}

/// Every tool name only a Room can supply.
fn room_owned_tool_names() -> impl Iterator<Item = &'static str> {
    ROOM_RESERVED_TOOL_NAMES
        .into_iter()
        .chain(ROOM_TURN_TOOL_NAMES)
        .chain(["retain", "recall", "memory_edit"])
}

const ROOM_RESERVED_TOOL_NAMES: [&str; 6] = [
    "room_history",
    room_resources::ROOM_LIST_TOOL,
    room_resources::ROOM_READ_TOOL,
    room_mail::MAIL_LIST_TOOL,
    room_mail::MAIL_READ_TOOL,
    room_mail::MAIL_SEARCH_TOOL,
];

/// Whether one immutable admission capability permits a concrete runtime tool.
///
/// Plain entries and `builtin:` name exact tools. Provider entries authorize
/// only that provider's namespaced tools; prefix matching is delimiter-bound so
/// `subprocess:git` cannot authorize `plugin__github__*`.
fn capability_authorizes_tool(capabilities: &[String], tool_name: &str) -> bool {
    capabilities.iter().any(|capability| {
        capability == tool_name
            || capability
                .strip_prefix("builtin:")
                .is_some_and(|name| name == tool_name)
            || capability
                .strip_prefix("subprocess:")
                .is_some_and(|name| tool_name.starts_with(&format!("plugin__{name}__")))
            || capability
                .strip_prefix("mcp:")
                .is_some_and(|name| tool_name.starts_with(&format!("mcp__{name}__")))
    })
}

/// Apply final Room authority after every ambient provider has been assembled.
///
/// `room_history`, the `room_list`/`room_read` resource tools and the three
/// `room_mail_*` names are reserved tool names: an ambient provider can never
/// impersonate an opaque admitted reader, just as [`ROOM_TURN_TOOL_NAMES`] can
/// never be impersonated by a same-named ambient provider. Room-owned
/// memory/history/mail tools are appended after the ambient intersection so an
/// empty Phase 1 ceiling can coexist with these narrow read authorities.
/// `tools_disabled` is stronger than every admitted handle.
#[allow(clippy::too_many_arguments)]
fn apply_admitted_room_tools(
    mut tools: Vec<SharedTool>,
    authorized_capabilities: Option<&[String]>,
    memory: &PromptMemory,
    room_history: Option<&AdmittedRoomHistory>,
    room_resources: Option<&AdmittedRoomResources>,
    room_mail: Option<&AdmittedRoomMail>,
    room_turn_tools: Option<&AdmittedRoomTurnTools>,
    tools_disabled: bool,
) -> Vec<SharedTool> {
    if tools_disabled {
        return Vec::new();
    }
    tools.retain(|tool| {
        !ROOM_RESERVED_TOOL_NAMES.contains(&tool.name())
            && !ROOM_TURN_TOOL_NAMES.contains(&tool.name())
    });
    if !matches!(memory, PromptMemory::Operator) {
        tools.retain(|tool| !memory_tools::is_memory_tool(tool.name()));
    }
    if let Some(capabilities) = authorized_capabilities {
        tools.retain(|tool| capability_authorizes_tool(capabilities, tool.name()));
    }
    if let Some(history) = room_history {
        tools.push(history.tool());
    }
    if let Some(resources) = room_resources {
        tools.extend(resources.tools());
    }
    if let Some(mail) = room_mail {
        tools.extend(mail.tools());
    }
    if let Some(voice) = room_turn_tools {
        tools.extend(voice.tools.iter().cloned());
    }
    tools
}

/// The reserved name of the daemon-owned device action tool (#526). Only the
/// opaque admitted handle below can supply it.
pub const DEVICE_ACTION_TOOL: &str = "device_action";

/// Daemon-admitted room voice tools and, for a binding that holds a device
/// grant, the device action tool. Names are reserved, while each concrete
/// implementation owns generation/session/cancellation validation at its write.
///
/// The first two are every Local turn's own thread voice (`room_post_update`,
/// `room_ask`). The remaining tools require grants on the room binding.
/// The daemon checks those grants before building each tool.
#[derive(Clone)]
pub struct AdmittedRoomTurnTools {
    tools: Vec<SharedTool>,
}

/// Reserved room-turn tool names, in admission order. A name here is stripped
/// from every ambient provider so nothing can impersonate an admitted handle.
pub const ROOM_TURN_TOOL_NAMES: [&str; 16] = [
    "room_post_update",
    "room_ask",
    "file_issue",
    "room_post",
    "web_fetch",
    "github_read",
    DEVICE_ACTION_TOOL,
    "agentsworld_status",
    "agentsworld_list_jobs",
    "agentsworld_job",
    "agentsworld_stop_job",
    "agentsworld_retry_job",
    "agentsworld_answer_job",
    "agentsworld_land_pr",
    "agentsworld_pause_all",
    "agentsworld_resume_all",
];

impl AdmittedRoomTurnTools {
    fn from_admission(
        admission: &impl RoomHistoryAdmission,
        tools: Vec<SharedTool>,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !admission.admitted_room_key().is_empty()
                && !admission.admitted_agent_member_id().is_empty()
                && admission.admitted_generation() > 0,
            "room admission unavailable"
        );
        let mut names = std::collections::HashSet::new();
        anyhow::ensure!(
            !tools.is_empty()
                && tools.len() <= ROOM_TURN_TOOL_NAMES.len()
                && tools.iter().all(|tool| {
                    ROOM_TURN_TOOL_NAMES.contains(&tool.name()) && names.insert(tool.name())
                }),
            "invalid room turn tools"
        );
        Ok(Self { tools })
    }
}

impl PromptControl {
    pub fn with_room_turn_tools(mut self, tools: AdmittedRoomTurnTools) -> Self {
        self.room_turn_tools = Some(tools);
        self
    }

    pub fn room_turn_tool_names(&self) -> Vec<String> {
        self.room_turn_tools
            .as_ref()
            .map(|voice| {
                voice
                    .tools
                    .iter()
                    .map(|tool| tool.name().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Test-only observation of the reserved reader names an admitted Room
    /// handle supplies (`room_history`, `room_list`, `room_read`, and the
    /// `room_mail_*` readers). Proves the opaque handles reached a turn's
    /// control without exposing the handles.
    ///
    /// Observation only; it confers no authority. Compiled only for this
    /// crate's own tests or under the `test-observe` feature, which production
    /// builds never enable. A `cfg(test)` item here is not visible in a
    /// dependent crate's test build, so dependent crates enable the feature
    /// from their dev-dependencies.
    #[cfg(any(test, feature = "test-observe"))]
    pub fn room_reader_tool_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        if self.room_history.is_some() {
            names.push("room_history".to_string());
        }
        if let Some(resources) = &self.room_resources {
            names.extend(resources.tools().iter().map(|tool| tool.name().to_string()));
        }
        if let Some(mail) = &self.room_mail {
            names.extend(mail.tools().iter().map(|tool| tool.name().to_string()));
        }
        names
    }

    pub fn new(permission: Arc<dyn PermissionPolicy>) -> Self {
        Self {
            permission,
            cancel: None,
            event_sink: None,
            thinking_level: None,
            model_id: None,
            tool_allowlist: None,
            strict_tool_allowlist: None,
            agent_name: None,
            agent_model: None,
            agent_fallback: None,
            exact_model: false,
            agent_capabilities: None,
            authorized_capabilities: None,
            memory: PromptMemory::Operator,
            room_history: None,
            room_resources: None,
            room_mail: None,
            room_turn_tools: None,
            tools_disabled: false,
            hashline_edits: false,
            artifact_spill: false,
            // TRUE by default: direct/legacy callers keep today's behavior; only
            // the daemon's profile resolution turns it off (voice) — TASK-26.
            code_intelligence: true,
            command_output_minimization: false,
            structural_edits: false,
            display_title: None,
            agent_instructions: None,
            extra_tools: Vec::new(),
            requested_model: None,
            requested_provider: None,
            reroute_reason: None,
            steering: None,
            notices: None,
        }
    }

    /// Tell the `Notification` hooks what this turn waits for.
    pub fn with_notices(mut self, notices: Option<TurnNotices>) -> Self {
        self.notices = notices;
        self
    }

    /// Let the operator steer this turn through `inbox` (see
    /// [`PromptControl::steering`]).
    pub fn with_steering(mut self, inbox: Arc<ocean_runtime::SteeringInbox>) -> Self {
        self.steering = Some(inbox);
        self
    }

    /// Append turn-bound tools (see [`PromptControl::extra_tools`]).
    pub fn with_extra_tools(mut self, tools: Vec<SharedTool>) -> Self {
        self.extra_tools.extend(tools);
        self
    }

    /// Disable every tool for this turn. This is the fail-closed control for
    /// contexts that must never execute capabilities; do not substitute an
    /// empty allowlist, which `with_tool_allowlist` treats as no narrowing.
    pub fn without_tools(mut self) -> Self {
        self.tools_disabled = true;
        self
    }

    /// Enable the hashline-edit harness for this turn (W1). Set from the
    /// surface's effective `HarnessProfile` capabilities on the daemon side.
    pub fn with_hashline_edits(mut self, on: bool) -> Self {
        self.hashline_edits = on;
        self
    }

    /// Gate the `lsp` code-intelligence tool for this turn (TASK-26). Set from
    /// the surface's effective `HarnessProfile` capabilities on the daemon side.
    pub fn with_code_intelligence(mut self, on: bool) -> Self {
        self.code_intelligence = on;
        self
    }

    /// Enable structural edits for a client with explicit preview approval.
    pub fn with_structural_edits(mut self, on: bool) -> Self {
        self.structural_edits = on;
        self
    }

    /// Enable the artifact-spill harness for this turn (W3). Set from the
    /// surface's effective `HarnessProfile` capabilities on the daemon side.
    pub fn with_artifact_spill(mut self, on: bool) -> Self {
        self.artifact_spill = on;
        self
    }

    /// Enable provider-only command-output minimization for this turn (M2c).
    /// Requires `artifact_spill` and a bound session to activate in the
    /// runtime; live events, checkpoints, and saved session history stay raw.
    pub fn with_command_output_minimization(mut self, on: bool) -> Self {
        self.command_output_minimization = on;
        self
    }

    /// Narrow this turn's toolset to the named tools (folder-as-agent allowlist).
    pub fn with_tool_allowlist(mut self, tools: Vec<String>) -> Self {
        self.tool_allowlist = (!tools.is_empty()).then_some(tools);
        self
    }

    /// Name the agent that declared this turn's allowlist.
    pub fn with_agent_name(mut self, name: impl Into<String>) -> Self {
        self.agent_name = Some(name.into());
        self
    }

    /// Capture a strict exact-name ceiling, enforced after every tool addition.
    /// An empty ceiling refuses execution; use `without_tools` for a no-tools turn.
    pub fn with_strict_tool_allowlist(mut self, tools: Vec<String>) -> Self {
        self.strict_tool_allowlist = Some(tools);
        self
    }

    /// Bind a folder-as-agent's declared tier-1 subprocess capabilities for this
    /// turn (A2). `caps` are launched (relative commands resolved against
    /// `agent_root`) and their tools merged into the turn's registry. An empty
    /// `caps` list leaves the turn registry unchanged.
    pub fn with_agent_capabilities(
        mut self,
        agent_root: PathBuf,
        caps: Vec<agentdir::SubprocessCapability>,
    ) -> Self {
        self.agent_capabilities = (!caps.is_empty()).then_some((agent_root, caps));
        self
    }

    /// Limit the turn to these capabilities, after all providers are built. An
    /// empty list permits no tool.
    pub fn with_authorized_capabilities(mut self, capabilities: Vec<String>) -> Self {
        self.authorized_capabilities = Some(capabilities);
        self
    }

    /// Remove operator-global memory from this turn's tools and system prompt.
    pub fn without_operator_memory(mut self) -> Self {
        self.memory = PromptMemory::Disabled;
        self
    }

    /// Replace operator-global memory with one opaque admitted Room handle.
    pub fn with_room_memory(mut self, room: AdmittedRoomMemory) -> Self {
        self.memory = PromptMemory::Room(room);
        self
    }

    /// Attach one opaque admitted durable Room-history reader to this turn.
    pub fn with_room_history(mut self, history: AdmittedRoomHistory) -> Self {
        if matches!(self.memory, PromptMemory::Operator) {
            self.memory = PromptMemory::Disabled;
        }
        self.room_history = Some(history);
        self
    }

    /// Attach one opaque admitted contributed-folder reader to this turn
    /// (Rooms Phase 2d). Same memory rule as history: a room turn never
    /// carries operator memory.
    pub fn with_room_resources(mut self, resources: AdmittedRoomResources) -> Self {
        if matches!(self.memory, PromptMemory::Operator) {
            self.memory = PromptMemory::Disabled;
        }
        self.room_resources = Some(resources);
        self
    }

    /// Attach one opaque admitted read-only mailbox reader to this turn
    /// (issue #553). Same memory rule as history: a room turn never carries
    /// operator memory.
    pub fn with_room_mail(mut self, mail: AdmittedRoomMail) -> Self {
        if matches!(self.memory, PromptMemory::Operator) {
            self.memory = PromptMemory::Disabled;
        }
        self.room_mail = Some(mail);
        self
    }

    /// Set the folder-as-agent's declared model (fail-soft; see the field doc).
    pub fn with_agent_model(mut self, model: Option<String>) -> Self {
        self.agent_model = model.filter(|m| !m.trim().is_empty());
        self
    }

    /// Apply the named agent's stand-in policy independently of model selection.
    pub fn with_agent_fallback(mut self, fallback: Option<agentdir::ModelFallback>) -> Self {
        self.agent_fallback = fallback;
        self
    }

    /// Refuse every stand-in for this turn, whatever the agent's policy allows,
    /// and report the provider's own error. Another login of the same provider
    /// may still serve the turn.
    pub fn with_exact_model(mut self, exact: bool) -> Self {
        self.exact_model = exact;
        self
    }

    /// The stand-in policy in force: an exact-model turn allows none.
    fn fallback_policy(&self) -> Option<&agentdir::ModelFallback> {
        if self.exact_model {
            return Some(&agentdir::ModelFallback::Disabled(
                agentdir::NoModelFallback::None,
            ));
        }
        self.agent_fallback.as_ref()
    }

    fn permits_fallback(&self, selection: &ocean_providers::ModelSelection) -> bool {
        self.fallback_policy()
            .is_none_or(|policy| policy.allows(selection))
    }

    fn with_requested_model_error(&self, attempt_error: String) -> String {
        match (&self.requested_model, &self.reroute_reason) {
            (Some(model), Some(reason)) => {
                format!("{model} could not run ({reason}). {attempt_error}")
            }
            _ => attempt_error,
        }
    }

    pub fn yolo(allow_mutating: bool) -> Self {
        Self::new(Arc::new(StaticPermissionPolicy { allow_mutating }))
    }

    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = Some(cancel);
        self
    }

    pub fn with_event_sink(mut self, sink: mpsc::UnboundedSender<AgentEvent>) -> Self {
        self.event_sink = Some(sink);
        self
    }

    /// Override the reasoning effort for this turn only (does not touch the
    /// runtime's global `thinking_level`).
    pub fn with_thinking_level(mut self, level: Option<ocean_protocol::ThinkingLevel>) -> Self {
        self.thinking_level = level;
        self
    }

    /// Pin this turn to a specific model alias without touching global state
    /// (OCEAN-36). `None` (or an empty string) leaves the global model in force.
    pub fn with_model_id(mut self, model_id: Option<String>) -> Self {
        self.model_id = model_id.filter(|m| !m.trim().is_empty());
        self
    }

    /// Provide the human-facing session label (the pre-composition user prompt)
    /// the runtime stores as the session `title` on its first turn. `None` or a
    /// blank string leaves it unset, so the read side derives the label from the
    /// first user message instead.
    pub fn with_display_title(mut self, title: Option<String>) -> Self {
        self.display_title = title.filter(|t| !t.trim().is_empty());
        self
    }

    /// Deliver a folder-as-agent's instructions as system-level context for
    /// this turn (see [`PromptControl::agent_instructions`]). Blank is `None`.
    pub fn with_agent_instructions(mut self, instructions: Option<String>) -> Self {
        self.agent_instructions = instructions.filter(|i| !i.trim().is_empty());
        self
    }
}

struct StaticPermissionPolicy {
    allow_mutating: bool,
}

#[async_trait]
impl PermissionPolicy for StaticPermissionPolicy {
    async fn check(&self, _tool_name: &str, _args: &Value) -> PermissionDecision {
        if self.allow_mutating {
            PermissionDecision::Allow
        } else {
            PermissionDecision::Deny {
                reason: "this static policy denies all mutating tools and has no interactive approval path; it is only reached by SDK embedders that constructed the agent with PromptControl::yolo(false). The daemon does NOT use this policy — live daemon turns gate through DaemonPermissionPolicy, which prompts the operator. To allow mutating tools here, build the embedder with PromptControl::yolo(true).".into(),
            }
        }
    }
}

/// Assemble the capability registry: built-ins first, then one provider per
/// configured MCP server. Built-ins-first ordering means an MCP server can never
/// shadow a built-in tool name (the registry dedups first-wins).
///
/// Secrets are resolved by env-var name from the daemon's process environment
/// (`std::env::var`), which is loaded from `tools.env`. Names only ever leave
/// this layer; values are injected straight into the child by `ocean-mcp` and
/// are never logged.
struct BuiltCapabilities {
    registry: CapabilityRegistry,
    /// The same provider the registry serves browser tools from, kept so the
    /// daemon can close, list and take over session browsers.
    browser: Option<Arc<ocean_runtime::tools::browser::BrowserProvider>>,
    memory_factory: Option<memory_tools::MemoryToolsFactory>,
    startup_native_mcp: std::collections::HashSet<String>,
}

/// Marks one running turn on the session's browser. Ocean has no "session
/// ended" event, so the end of a turn is the release signal: when this guard
/// drops, the browser provider starts the session's `release_after_turn_secs`
/// window, and closes the session's browser (giving back its pool lease) if no
/// new turn starts inside it. Dropping covers every way a turn ends, including
/// cancellation and panics.
struct BrowserTurn {
    browser: Option<Arc<ocean_runtime::tools::browser::BrowserProvider>>,
    session_id: String,
}

impl BrowserTurn {
    fn start(
        browser: Option<Arc<ocean_runtime::tools::browser::BrowserProvider>>,
        session_id: String,
    ) -> Self {
        if let Some(browser) = &browser {
            browser.turn_started(&session_id);
        }
        Self {
            browser,
            session_id,
        }
    }
}

impl Drop for BrowserTurn {
    fn drop(&mut self) {
        if let Some(browser) = &self.browser {
            browser.turn_finished(&self.session_id);
        }
    }
}

/// Turn the `[browser]` table into the provider's settings. The pool token is
/// looked up on every pool call (auth file `browser-pool` block or
/// `OCEAN_BROWSER_POOL_TOKEN`), never stored here.
fn browser_provider_config(
    config_dir: &Path,
    section: &config::BrowserSection,
) -> ocean_runtime::tools::browser::BrowserProviderConfig {
    use ocean_runtime::tools::browser::{BrowserProviderConfig, RemoteBrowserConfig};

    // Shared mode is the default local behaviour: one visible Chrome on the
    // persistent profile for every session. The remote backend is always per
    // session and ignores it.
    let shared_profile = (section.backend == config::BrowserBackend::Local
        && section.local_mode == config::BrowserLocalMode::Shared)
        .then(|| config_dir.join("chrome-profile"));
    let extension_dir = {
        let p = config_dir.join("chrome-extension");
        ((shared_profile.is_some() || section.headful) && p.exists()).then_some(p)
    };
    let remote = match (section.backend, &section.pool_url) {
        (config::BrowserBackend::Remote, Some(pool_url)) => Some(RemoteBrowserConfig {
            pool_url: pool_url.clone(),
            token: Arc::new(ocean_providers::resolve_browser_pool_token),
            fallback_local: section.fallback_local,
            seed_profile: section
                .seed_profile
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            takeover_ttl: std::time::Duration::from_secs(section.takeover_ttl_secs),
        }),
        _ => None,
    };
    BrowserProviderConfig {
        headful: section.headful,
        seed_profile: section.seed_profile.clone(),
        max_sessions: section.max_sessions,
        idle_secs: section.idle_secs,
        temp_root: None,
        extension_dir,
        chrome_executable: resolve_chrome_for_testing(config_dir),
        remote,
        release_after_turn_secs: section.release_after_turn_secs,
        shared_profile,
    }
}

/// The built-in tools, with the search engine that `OCEAN_SEARCH_ENGINE` names.
fn builtin_provider(config_dir: &Path) -> BuiltinProvider {
    let setting = std::env::var_os("OCEAN_SEARCH_ENGINE").unwrap_or_default();
    BuiltinProvider::with_artifact_state(config_dir)
        .with_search_engine(search_engine(&setting.to_string_lossy()))
}

fn search_engine(setting: &str) -> SearchEngine {
    match setting.trim() {
        "" | "classic" => SearchEngine::Classic,
        // On Windows it would read files with the hidden attribute.
        "native" if cfg!(unix) => SearchEngine::Native,
        other => {
            tracing::warn!("OCEAN_SEARCH_ENGINE={other:?} is not available here; using classic");
            SearchEngine::Classic
        }
    }
}

async fn build_capability_registry(
    config_dir: &Path,
    cfg: &DaemonConfig,
    longhouse: Option<ocean_longhouse::LonghouseRegistryHandle>,
    owned_plugins: &OwnedPlugins,
) -> BuiltCapabilities {
    let mut providers: Vec<Arc<dyn CapabilityProvider>> =
        vec![Arc::new(builtin_provider(config_dir))];

    // Browser control. With the default-off `legacy-chromium` feature, Chrome
    // is launched lazily on the first turn that asks for tools (see
    // BrowserProvider); without it the provider registers the same 19 tool
    // schemas but every execute returns `browser_host_unavailable` and no
    // Chromium dependency exists in the build. In legacy mode we drive
    // **Chrome for Testing** with its own dedicated profile (NOT the user's
    // everyday Chrome): current stable Chrome (137+) removed `--load-extension`,
    // so the Ocean cockpit extension only auto-loads in CfT — and a dedicated
    // profile means we never conflict with (or require quitting) the user's
    // running Chrome. The user logs into their accounts once inside Ocean's
    // CfT; the profile persists them.
    //
    // `[browser]` in ocean.toml picks the browser: by default one shared
    // visible Chrome on `chrome-profile`; with `local_mode = "per_session"` a
    // private headless Chrome per session; with `backend = "remote"` a browser
    // computer leased from the browser pool per session. A `[browser]` that
    // cannot be used means no browser.
    let mut browser = None;
    if let Some(section) = &cfg.browser {
        let provider = Arc::new(ocean_runtime::tools::browser::BrowserProvider::with_config(
            browser_provider_config(config_dir, section),
        ));
        providers.push(provider.clone());
        // Whole-computer and phone control. Only the remote backend has a box,
        // so this registers nothing for the local one. Plain HTTP to the pool:
        // no Chromium code is involved, in any build.
        if let Some(device) = ocean_runtime::tools::device::DeviceProvider::new(
            provider.clone(),
            section.phones,
            std::time::Duration::from_secs(section.idle_secs),
            std::time::Duration::from_secs(section.release_after_turn_secs),
        ) {
            providers.push(Arc::new(device));
        }
        browser = Some(provider);
    }

    // Code intelligence (W5 of the OMP port). Cheap to register: the provider
    // offers the `lsp` tool only for workspaces where a known language server's
    // root marker AND binary are both present (rust-analyzer, tsserver,
    // pyright, gopls); servers spawn lazily on first use and are shared
    // process-wide per (server, workspace-root).
    providers.push(Arc::new(ocean_lsp::LspProvider));

    // All memory verbs share the SQLite store. Session/Room authority binds
    // their partition during turn assembly.
    let memory_factory =
        match memory_tools::MemoryToolsFactory::open(&config_dir.join("memory.sqlite")) {
            Ok(factory) => Some(factory),
            Err(e) => {
                tracing::warn!(error = %e, "memory store unavailable; memory tools disabled");
                None
            }
        };

    // Offshore dispatch: agent work on the remote (tailnet) Ocean daemon inside
    // per-job git worktrees. Registered only when `[offshore]` is present AND
    // enabled — otherwise nothing changes. Construction is pure (the tools hold
    // config; nothing dials out until one executes), mirroring BrowserProvider's
    // lazy posture.
    if let Some(offshore) = cfg.offshore.as_ref().filter(|o| o.enabled) {
        providers.push(Arc::new(
            ocean_runtime::tools::offshore::OffshoreProvider::new(
                ocean_runtime::tools::offshore::OffshoreConfig {
                    remote_url: offshore.remote_url.clone(),
                    ssh_host: offshore.ssh_host.clone(),
                    ssh_bin: offshore.ssh_bin().to_string(),
                    remote_root: offshore.remote_root().to_string(),
                    turn_timeout_secs: offshore.turn_timeout_secs(),
                },
            ),
        ));
    }

    // Load tools.env once. Process env takes precedence (an explicitly exported
    // var overrides the file), so the closure falls back to the file only when
    // the var isn't already set. We log only how many keys were loaded — never
    // names or values.
    let file_env = load_tools_env(config_dir);
    let mut search_servers = HashMap::new();

    for server in &cfg.mcp.server {
        let lookup = |name: &str| {
            std::env::var(name)
                .ok()
                .or_else(|| file_env.get(name).cloned())
        };
        let search_recipient = cfg.web_search.as_ref().is_some_and(|search| {
            search
                .providers
                .iter()
                .any(|target| target.server == server.name)
        });
        let connected = if search_recipient {
            ocean_mcp::McpProvider::connect_for_web_search(server, lookup, MCP_CONNECT_TIMEOUT)
                .await
        } else {
            ocean_mcp::McpProvider::connect(server, lookup, MCP_CONNECT_TIMEOUT).await
        };
        match connected {
            Ok(provider) => {
                let provider = Arc::new(provider);
                if search_recipient {
                    search_servers.insert(server.name.clone(), provider.clone());
                }
                providers.push(provider);
            }
            Err(e) => {
                // Connect only errors for an unusable *config* (e.g. stdio with
                // no command); server-side failures are already folded into an
                // empty provider inside connect().
                tracing::error!(server = %server.name, error = %e, "skipping misconfigured MCP server");
            }
        }
    }
    if let Some(search) = &cfg.web_search {
        providers.push(Arc::new(web_search::WebSearchProvider::new(
            search.clone(),
            search_servers,
        )));
    }

    // Discover + register subprocess plugins, the same way MCP servers are
    // discovered from config and folded in as providers. Each plugin's tools
    // require permission (PluginProvider tools report requires_permission ==
    // true), so they're gated by the daemon's PermissionPolicy exactly like
    // bash/write/edit and MCP tools — plugins never bypass the gate.
    for provider in discover_plugin_providers(config_dir, owned_plugins).await {
        providers.push(provider);
    }

    // Longhouse council ops as tools (OCEAN-118): convene a council /
    // read the board, namespaced `longhouse__*`. The provider holds the SAME
    // registry handle the daemon serves its `/v1/longhouse/topics*` routes off,
    // so tool-driven and operator-driven councils share one observable board.
    // Its tools report `requires_permission == true`, so they're gated by the
    // daemon's PermissionPolicy exactly like bash/write/edit and MCP/plugin
    // tools — agents never bypass the gate (post-OCEAN-54). When no handle is
    // supplied (tests / non-daemon embedders) the provider is simply omitted.
    if let Some(registry) = longhouse {
        providers.push(Arc::new(ocean_longhouse::LonghouseProvider::new(registry)));
    }

    BuiltCapabilities {
        registry: CapabilityRegistry::new(providers),
        browser,
        memory_factory,
        startup_native_mcp: cfg
            .mcp
            .server
            .iter()
            .map(|server| server.name.clone())
            .collect(),
    }
}

/// Resolve the plugins directory: `OCEAN_PLUGINS_DIR` if set, else
/// `<config_dir>/plugins`. Mirrors `config_dir_from_env`'s env-override posture.
fn plugins_dir(config_dir: &Path) -> PathBuf {
    if let Some(path) = std::env::var_os("OCEAN_PLUGINS_DIR") {
        return PathBuf::from(path);
    }
    config_dir.join(PLUGINS_DIRNAME)
}

/// Scan the plugins directory, parse each `plugin.toml`, launch its subprocess,
/// and wrap it in a [`PluginProvider`] for the registry.
///
/// Fail-soft throughout, mirroring MCP discovery: a missing or empty plugins
/// directory yields no providers and no error (unchanged behavior); a plugin
/// that fails to parse, launch, or list its tools is logged at warn and skipped
/// — it can never break registry construction or daemon startup. The plugin's
/// own `list_tools` failure is already absorbed into an empty,
/// `Unavailable`-health provider by `PluginProvider::connect`; we only skip when
/// the manifest can't be read or the subprocess can't be spawned at all.
async fn discover_plugin_providers(
    config_dir: &Path,
    owned_plugins: &OwnedPlugins,
) -> Vec<Arc<dyn CapabilityProvider>> {
    let dir = plugins_dir(config_dir);

    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        // No plugins directory is the normal case: no plugins, no error.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::warn!(dir = %dir.display(), error = %e, "could not read plugins dir; no plugins loaded");
            return Vec::new();
        }
    };

    let mut providers: Vec<Arc<dyn CapabilityProvider>> = Vec::new();
    for entry in entries.flatten() {
        let plugin_dir = entry.path();
        if !plugin_dir.is_dir() {
            continue;
        }
        let manifest_path = plugin_dir.join("plugin.toml");
        if !manifest_path.exists() {
            continue;
        }

        let manifest = match ocean_plugin::PluginManifest::from_path(&manifest_path) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(path = %manifest_path.display(), error = %e, "skipping plugin: manifest parse failed");
                continue;
            }
        };

        let plugin = match owned_plugins
            .launch(|| ocean_plugin::SubprocessPlugin::launch(&manifest, &plugin_dir))
        {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(plugin = %manifest.name, error = %e, "skipping plugin: failed to launch");
                continue;
            }
        };

        // connect() never errors on plugin-side failure: a plugin that can't
        // list tools becomes an empty, Unavailable provider rather than aborting
        // discovery.
        let provider = ocean_plugin::PluginProvider::connect(plugin).await;
        providers.push(Arc::new(provider));
    }

    providers
}

/// Bind a folder-as-agent's declared tier-1 **subprocess capabilities** into
/// runtime providers for a turn (A2 capability binding).
///
/// For each `[[subprocess_capability]]` in the agent's `agent.toml`, launch its
/// `command` as an `ocean-plugin` [`SubprocessPlugin`](ocean_plugin::SubprocessPlugin)
/// (relative commands/cwd resolved against `agent_root`) and adapt it with
/// [`PluginProvider::connect`](ocean_plugin::PluginProvider::connect), so the
/// agent's declared tools become callable alongside the built-ins — namespaced
/// `plugin__<name>__<tool>` and permission-gated exactly like every other plugin
/// tool. Reuses `ocean-plugin`'s subprocess JSON-RPC wholesale; no reimplementation.
///
/// **Fail-soft, mirroring MCP/plugin discovery and the agent model-honoring path
/// in `prompt()`:** a capability with an empty command, or one whose command
/// can't spawn, is logged at warn and skipped — it can NEVER kill the turn. The
/// plugin's own `list_tools` failure is already absorbed into an empty,
/// `Unavailable`-health provider by `connect`. An agent with no subprocess
/// capabilities yields an empty vec (behavior-neutral for every data-only agent).
async fn build_agent_capability_providers(
    caps: &[agentdir::SubprocessCapability],
    agent_root: &Path,
    mut occupied_tools: std::collections::HashSet<String>,
    owned_plugins: &OwnedPlugins,
) -> Vec<Arc<dyn CapabilityProvider>> {
    let canonical_agent_root = match std::fs::canonicalize(agent_root) {
        Ok(root) if root.is_dir() => root,
        Ok(root) => {
            tracing::warn!(agent_root = %root.display(), "skipping agent subprocess capabilities: agent root is not a directory");
            return Vec::new();
        }
        Err(error) => {
            tracing::warn!(agent_root = %agent_root.display(), %error, "skipping agent subprocess capabilities: could not canonicalize agent root");
            return Vec::new();
        }
    };

    let mut providers: Vec<Arc<dyn CapabilityProvider>> = Vec::new();
    let mut launched = std::collections::HashSet::new();
    for cap in caps {
        let name = cap.effective_name();
        let prefix = format!("plugin__{name}__");
        // Exact tool names arrive over RPC only after spawn. Reserve the whole
        // namespace so a duplicate declaration cannot start a second process.
        if launched.contains(&name) || occupied_tools.iter().any(|tool| tool.starts_with(&prefix)) {
            tracing::warn!(capability = %name, "skipping duplicate agent subprocess capability namespace");
            continue;
        }
        if cap.command.trim().is_empty() {
            tracing::warn!(
                capability = %name,
                "skipping agent subprocess capability: empty command"
            );
            continue;
        }

        // Resolve a relative command against the agent folder; an absolute path is
        // used as-is. Mirrors `SubprocessPlugin::launch`'s base-dir resolution for
        // a manifest `entry`, so a capability command is located exactly like a
        // plugin pack's `entry` (relative to the folder that declares it).
        let command = {
            let p = Path::new(&cap.command);
            if p.is_absolute() {
                cap.command.clone()
            } else {
                canonical_agent_root.join(p).to_string_lossy().into_owned()
            }
        };
        let requested_cwd = match cap.cwd.as_deref() {
            Some(cwd) if cwd.trim().is_empty() => {
                tracing::warn!(capability = %name, "skipping agent subprocess capability: empty cwd");
                continue;
            }
            Some(cwd) => {
                let path = Path::new(cwd);
                if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    canonical_agent_root.join(path)
                }
            }
            None => canonical_agent_root.clone(),
        };
        let current_dir = match std::fs::canonicalize(&requested_cwd) {
            Ok(path) if path.is_dir() => path,
            Ok(path) => {
                tracing::warn!(capability = %name, cwd = %path.display(), "skipping agent subprocess capability: cwd is not a directory");
                continue;
            }
            Err(error) => {
                tracing::warn!(capability = %name, cwd = %requested_cwd.display(), %error, "skipping agent subprocess capability: invalid cwd");
                continue;
            }
        };
        let env: Vec<(String, String)> = cap
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let options = ocean_plugin::LaunchOptions::new(current_dir).with_env(&env);

        let plugin = match owned_plugins.launch(|| {
            ocean_plugin::SubprocessPlugin::launch_command_with_options(
                &name, "0.0.0", &command, &cap.args, &options,
            )
        }) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(
                    capability = %name,
                    command = %command,
                    error = %e,
                    "skipping agent subprocess capability: failed to launch"
                );
                continue;
            }
        };
        // connect() never errors on a plugin-side failure: a plugin that can't
        // list tools becomes an empty, Unavailable provider rather than aborting.
        let provider = ocean_plugin::PluginProvider::connect(plugin).await;
        launched.insert(name);
        occupied_tools.extend(provider.tool_names().map(str::to_owned));
        providers.push(Arc::new(provider));
    }
    providers
}

/// Locate the Chrome for Testing binary the browser tools should drive. Current
/// stable Chrome removed `--load-extension`, so we need CfT for the cockpit
/// extension to auto-load. Resolution order:
///   1. OCEAN_CHROME_EXECUTABLE env (explicit override)
///   2. `<config_dir>/chrome-for-testing/.../Google Chrome for Testing` (staged)
///   3. None — chromiumoxide falls back to auto-detecting system Chrome (the
///      extension won't auto-load there, but navigation/screenshots still work)
fn resolve_chrome_for_testing(config_dir: &Path) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("OCEAN_CHROME_EXECUTABLE") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    let staged = config_dir
        .join("chrome-for-testing")
        .join("Google Chrome for Testing.app")
        .join("Contents")
        .join("MacOS")
        .join("Google Chrome for Testing");
    if staged.exists() {
        return Some(staged);
    }
    None
}

/// Parse `<config_dir>/tools.env` into a name→value map. Best-effort: a missing
/// file is normal (returns empty). Supports `KEY=VALUE` lines, `#` comments,
/// blank lines, an optional `export ` prefix, and surrounding quotes on the
/// value. Values are never logged — only the count of keys loaded.
fn load_tools_env(config_dir: &Path) -> HashMap<String, String> {
    let path = config_dir.join("tools.env");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return HashMap::new(),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "could not read tools.env");
            return HashMap::new();
        }
    };
    let mut map = HashMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        // Strip matching surrounding quotes from the value.
        let val = val.trim();
        let val = val
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| val.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(val);
        map.insert(key.to_string(), val.to_string());
    }
    if !map.is_empty() {
        tracing::info!(path = %path.display(), keys = map.len(), "loaded tools.env");
    }
    map
}

/// Resolve a fresh runtime state at startup. Model precedence:
///   1. explicit `OCEAN_MODEL` in the env (operator/CI override — always wins),
///   2. the last model the operator selected via `set_model` (persisted),
///   3. the provider layer's own fallback (true first run only).
///
/// This is why the daemon resumes on whatever you last used instead of snapping
/// back to a hardcoded model on every restart.
fn provider_env_for_config_dir(config_dir: &Path) -> ProviderEnv {
    let mut env = ProviderEnv::from_process();
    if let Some(dir) = config_dir.to_str() {
        env.vars.insert("OCEAN_CONFIG_DIR".into(), dir.into());
    }
    env
}

fn build_state_from_env(config_dir: &Path) -> anyhow::Result<RuntimeState> {
    let mut env = provider_env_for_config_dir(config_dir);
    if !env.vars.contains_key("OCEAN_MODEL") {
        if let Some(last) = load_last_model(config_dir) {
            env.vars.insert("OCEAN_MODEL".into(), last);
        }
    }
    state_from_provider_config(resolve_provider_config(&env)?)
}

/// Returns the provider of the REQUESTED route for a turn whose failover
/// reroute created this session — i.e. the provider the turn's selection
/// would have used WITHOUT failover (what the creation pin records), NOT the
/// provider that actually ran. The runtime state carries only the fallback's
/// `ProviderConfig` (the primary's is dropped after the reroute decision), so
/// the requested route's provider travels on the turn control as
/// `requested_provider`; when absent (ordinary creating turn, or a reroute
/// from before this field existed) the effective route's provider is returned
/// so the turn never fails over provenance bookkeeping.
fn requested_provider_route(effective_snapshot: &RuntimeState, control: &PromptControl) -> String {
    if let Some(provider) = control.requested_provider.clone() {
        return provider;
    }
    effective_snapshot
        .provider_config
        .selection
        .provider
        .as_str()
        .to_string()
}

/// Render one side of a `ModelRerouted` event. A reroute is a ROUTE change
/// (provider, model) — but when both routes carry the SAME model id, the bare
/// model strings would be identical and the event would read as a no-op
/// ("claude-opus-5-5 → claude-opus-5-5"). In that case each side is qualified
/// with its own route provider (`claude-code/claude-opus-5-5` →
/// `anthropic/claude-opus-5-5`). Different-model reroutes keep the bare model
/// ids, so existing event consumers see exactly what they saw before. Only
/// fixed route identifiers are ever placed in these strings — never provider
/// error text.
fn reroute_event_route(model: &str, provider: &str, other_model: &str) -> String {
    if model == other_model {
        format!("{provider}/{model}")
    } else {
        model.to_string()
    }
}

/// Build a runtime state from an already-resolved provider config.
fn state_from_provider_config(provider_config: ProviderConfig) -> anyhow::Result<RuntimeState> {
    let model = model_from_provider_config(&provider_config)?;
    let hub_upstream_api = provider_config
        .hub
        .as_ref()
        .map(|_| model_from_selection(&provider_config.selection).map(|upstream| upstream.api))
        .transpose()?;
    let api_key = provider_config
        .credential
        .as_ref()
        .map(|credential| credential.secret.expose().to_string());
    // `provider/model` (e.g. "deepseek/deepseek-v4-pro"). Shows the model, not
    // just the provider, so a within-provider swap (deepseek-chat →
    // deepseek-v4-pro) is visible in the readout. Drops the legacy
    // "ocean-native-" prefix — a relic of the pre-daemon monolith.
    let backend_name = format!(
        "{}/{}",
        provider_config.selection.provider.as_str(),
        provider_config.selection.model,
    );
    Ok(RuntimeState {
        model,
        hub_upstream_api,
        api_key,
        backend_name,
        provider_config,
    })
}

// Reject unsupported controls before durable admission and on every provider attempt.
fn validate_dispatch_control(
    snapshot: &RuntimeState,
    control: &PromptControl,
    cwd: &str,
) -> anyhow::Result<()> {
    validate_native_cli_control(&snapshot.model, control, cwd)?;
    // Validate before any provider attempt, persistence, or subprocess launch.
    // A plain fixed error is deliberately ineligible for provider failover.
    if control.strict_tool_allowlist.is_some() && !control.tools_disabled {
        anyhow::ensure!(
            control
                .agent_capabilities
                .as_ref()
                .is_none_or(|(_, caps)| caps.is_empty()),
            "required_named_agent_subprocess_unsupported"
        );
        anyhow::ensure!(
            control
                .strict_tool_allowlist
                .as_ref()
                .is_some_and(|tools| !tools.is_empty()),
            "required_named_agent_tools_unavailable"
        );
    }
    let fake_text_only = snapshot.provider_config.selection.provider == ProviderId::Fake
        && snapshot.model.id != ocean_runtime::FAKE_TOOL_MODEL
        && snapshot.model.id != ocean_runtime::FAKE_SURFACE_MODEL;
    anyhow::ensure!(
        !fake_text_only || control.strict_tool_allowlist.is_none() || control.tools_disabled,
        "required_named_agent_tools_unavailable"
    );
    Ok(())
}

// A rejected native route cannot serve as an automatic fallback. Keep the
// explicit route and dispatch checks in place for all actual attempts.
fn compatible_fallback(
    candidates: Vec<ProviderConfig>,
    control: &PromptControl,
    cwd: &str,
) -> Option<RuntimeState> {
    candidates
        .into_iter()
        .filter_map(|config| state_from_provider_config(config).ok())
        .find(|state| validate_native_cli_control(&state.model, control, cwd).is_ok())
}

// Native delegation is unrestricted host execution, not Ocean tool mediation.
// Reject before accepting/persisting a user turn or spawning any subprocess.
fn validate_native_cli_control(
    model: &Model,
    control: &PromptControl,
    cwd: &str,
) -> anyhow::Result<()> {
    if model.api != "native-cli" {
        return Ok(());
    }
    anyhow::ensure!(
        !control.tools_disabled
            && control.tool_allowlist.is_none()
            && control.strict_tool_allowlist.is_none()
            && control.agent_capabilities.is_none()
            && control.authorized_capabilities.is_none()
            && !matches!(control.memory, PromptMemory::Room(_))
            && control.room_history.is_none()
            && control.room_resources.is_none()
            && control.room_mail.is_none()
            && control.room_turn_tools.is_none()
            && control.extra_tools.is_empty(),
        "native_cli_restricted_context_unsupported"
    );
    // A sandboxed native CLI (grok) is approved once per launch in
    // `approve_sandboxed_native_cli`; every other native CLI runs unrestricted
    // and needs the daemon's explicit skip-all policy.
    if native_cli_sandbox(model).is_none() {
        anyhow::ensure!(
            !control.permission.should_check(
                "native_cli",
                &native_cli_permission_args(model, cwd),
                true
            ),
            "native_cli_requires_explicit_skip_all_permissions"
        );
    }
    Ok(())
}

fn native_cli_sandbox(model: &Model) -> Option<&'static str> {
    if model.api != "native-cli" {
        return None;
    }
    ocean_protocol::providers::native_cli::native_cli_sandbox(&model.provider)
}

fn native_cli_permission_args(model: &Model, cwd: &str) -> serde_json::Value {
    ocean_protocol::providers::native_cli::native_cli_permission_args(&model.provider, cwd)
}

fn native_cli_launch_permission_args(
    model: &Model,
    cwd: &str,
    launch_id: uuid::Uuid,
) -> serde_json::Value {
    let mut args = native_cli_permission_args(model, cwd);
    args["launch_id"] = serde_json::Value::String(launch_id.to_string());
    args
}

/// One permission decision for a sandboxed native CLI's first launch. Under a
/// skip-all policy it is allowed without asking; otherwise the turn's
/// submitter (an operator, or AgentsWorld holding the decision token) decides.
/// Later launches in the same turn (steering rounds) are gated again in the
/// runtime loop (`ocean_runtime::agent_loop`).
async fn approve_sandboxed_native_cli(
    model: &Model,
    control: &PromptControl,
    cwd: &str,
) -> anyhow::Result<()> {
    if native_cli_sandbox(model).is_none() {
        return Ok(());
    }
    let args = native_cli_launch_permission_args(model, cwd, uuid::Uuid::new_v4());
    if !control.permission.should_check("native_cli", &args, true) {
        return Ok(());
    }
    let cancel = control.cancel.as_ref();
    match control.permission.check("native_cli", &args).await {
        PermissionDecision::Allow | PermissionDecision::AllowSession => Ok(()),
        // A cancel answers the open question with a refusal.
        PermissionDecision::Deny { .. } if cancel.is_some_and(|cancel| cancel.is_cancelled()) => {
            Err(AgentError::Cancelled.into())
        }
        PermissionDecision::Deny { reason } => {
            anyhow::bail!("native_cli_permission_denied: {reason}")
        }
    }
}

fn model_from_provider_config(config: &ProviderConfig) -> anyhow::Result<Model> {
    let mut model = model_from_selection(&config.selection)?;
    if let Some(hub) = &config.hub {
        model.api = "ocean-hub".into();
        model.provider = config.selection.provider.as_str().into();
        model.base_url.clone_from(&hub.base_url);
    }
    Ok(model)
}

fn model_from_selection(selection: &ocean_providers::ModelSelection) -> anyhow::Result<Model> {
    match selection.provider {
        ProviderId::Grok | ProviderId::Cursor | ProviderId::Antigravity => {
            let mut model = Model::openai_compat(
                selection.provider.as_str(),
                selection.model.clone(),
                String::new(),
                selection.context_window,
                selection.max_output_tokens,
            );
            model.api = "native-cli".into();
            Ok(model)
        }
        ProviderId::Glm | ProviderId::Xai => {
            let mut model = Model::openai_compat(
                selection.provider.as_str(),
                selection.model.clone(),
                selection.base_url.clone(),
                selection.context_window,
                selection.max_output_tokens,
            );
            model.supports_images =
                selection.provider == ProviderId::Xai || selection.model == "glm-5.3-flash";
            model.reasoning = selection.provider == ProviderId::Xai;
            Ok(model)
        }
        // The selection keeps `@<peer>` in its model id; the peer is sent the
        // model's own name.
        ProviderId::Mesh => Ok(Model::openai_compat(
            selection.provider.as_str(),
            ocean_providers::mesh_wire_model(&selection.model),
            selection.base_url.clone(),
            selection.context_window,
            selection.max_output_tokens,
        )),
        ProviderId::DeepSeek
        | ProviderId::OpenAiCompatible
        | ProviderId::Ollama
        | ProviderId::LlamaCpp
        | ProviderId::MiniMax
        | ProviderId::Kimi
        | ProviderId::Fake => Ok(Model::openai_compat(
            selection.provider.as_str(),
            selection.model.clone(),
            selection.base_url.clone(),
            selection.context_window,
            selection.max_output_tokens,
        )),
        ProviderId::OpenAi if ocean_providers::openai_uses_responses(&selection.model) => {
            Ok(Model::openai_responses(
                selection.model.clone(),
                selection.base_url.clone(),
                selection.context_window,
                selection.max_output_tokens,
            ))
        }
        ProviderId::OpenAi => Ok(match selection.model.as_str() {
            "gpt-4o" => Model::openai_gpt_4o(),
            "gpt-4o-mini" => Model::openai_gpt_4o_mini(),
            _ => {
                // Genuine OpenAI endpoint, just an id outside the named
                // constructors (gpt-4.1 / gpt-5 / o3 …) — all current OpenAI
                // chat models take image parts, so keep vision on even though
                // the compat constructor defaults it off for third-party
                // backends (OCEAN-386).
                let mut m = Model::openai_compat(
                    selection.provider.as_str(),
                    selection.model.clone(),
                    selection.base_url.clone(),
                    selection.context_window,
                    selection.max_output_tokens,
                );
                m.supports_images = true;
                m
            }
        }),
        ProviderId::OpenAiCodex => Ok(Model::codex(
            selection.model.clone(),
            selection.context_window,
            selection.max_output_tokens,
        )),
        ProviderId::OpenAiChatGpt => Ok(Model::openai_responses(
            selection.model.clone(),
            selection.base_url.clone(),
            selection.context_window,
            selection.max_output_tokens,
        )),
        ProviderId::KimiCoding => {
            let mut model = Model::kimi_coding_k3(
                selection.base_url.clone(),
                selection.context_window,
                selection.max_output_tokens,
            );
            // The constructor defaults to k3.1-pro; keep the selected catalog id
            // (for example k3.1-pro-highspeed) on the wire model.
            model.id = selection.model.clone();
            Ok(model)
        }
        ProviderId::Anthropic => Ok(match selection.model.as_str() {
            "claude-opus-5-6" => Model::anthropic_claude_opus_5_6(),
            "claude-sonnet-5-6" => Model::anthropic_claude_sonnet_5_6(),
            "claude-opus-5-5" => Model::anthropic_claude_opus_5_5(),
            "claude-sonnet-5-5" => Model::anthropic_claude_sonnet_5_5(),
            "claude-opus-5" => Model::anthropic_claude_opus_5(),
            "claude-sonnet-5" => Model::anthropic_claude_sonnet_5(),
            "claude-haiku-5-5" => Model::anthropic_claude_haiku_5_5(),
            "claude-haiku-4-5" => Model::anthropic_claude_haiku_4_5(),
            "claude-fable-5-2" => Model::anthropic_claude_fable_5_2(),
            "claude-fable-5-1" => Model::anthropic_claude_fable_5_1(),
            "claude-fable-5" => Model::anthropic_claude_fable_5(),
            // Legacy ids — pinned sessions from before the 2026-07 refresh.
            "claude-opus-4-8" => Model::anthropic_claude_opus_4_8(),
            "claude-sonnet-4-6" => Model::anthropic_claude_sonnet_4_6(),
            "claude-opus-4-7" => Model::anthropic_claude_opus_4_7(),
            _ => {
                anyhow::bail!("unsupported anthropic model '{}'", selection.model);
            }
        }),
        ProviderId::Google => Ok(match selection.model.as_str() {
            "gemini-2.0-flash" => Model::gemini_2_0_flash(),
            id if id.starts_with("gemini-") => {
                Model::gemini(id, selection.context_window, selection.max_output_tokens)
            }
            _ => {
                anyhow::bail!("unsupported google model '{}'", selection.model);
            }
        }),
        ProviderId::ClaudeCode => Ok(match selection.model.as_str() {
            "claude-code-opus-5-6" | "claude-opus-5-6" => Model::anthropic_claude_opus_5_6(),
            "claude-code-sonnet-5-6" | "claude-sonnet-5-6" => Model::anthropic_claude_sonnet_5_6(),
            "claude-code-opus-5-5" | "claude-opus-5-5" => Model::anthropic_claude_opus_5_5(),
            "claude-code-sonnet-5-5" | "claude-sonnet-5-5" => Model::anthropic_claude_sonnet_5_5(),
            // The claude-code alias maps to the REAL Anthropic API model id on
            // the wire — "claude-code-sonnet-5" is never sent to the API.
            "claude-code-fable-5-2" | "claude-fable-5-2" => Model::anthropic_claude_fable_5_2(),
            "claude-code-fable-5-1" | "claude-fable-5-1" => Model::anthropic_claude_fable_5_1(),
            "claude-code-fable-5" | "claude-fable-5" => Model::anthropic_claude_fable_5(),
            "claude-code-opus-5" | "claude-opus-5" => Model::anthropic_claude_opus_5(),
            "claude-code-sonnet-5" | "claude-sonnet-5" => Model::anthropic_claude_sonnet_5(),
            "claude-code-haiku-5-5" | "claude-haiku-5-5" => Model::anthropic_claude_haiku_5_5(),
            "claude-code-haiku-4-5" | "claude-haiku-4-5" => Model::anthropic_claude_haiku_4_5(),
            // Legacy ids — pinned sessions from before the 2026-07 refresh.
            "claude-code-opus-4-8" | "claude-opus-4-8" => Model::anthropic_claude_opus_4_8(),
            "claude-code-sonnet-4-6" | "claude-sonnet-4-6" => Model::anthropic_claude_sonnet_4_6(),
            "claude-code-opus-4-7" | "claude-opus-4-7" => Model::anthropic_claude_opus_4_7(),
            _ => {
                anyhow::bail!("unsupported claude-code model '{}'", selection.model);
            }
        }),
    }
}

/// Map a resolved provider credential's kind onto the protocol wire auth
/// method so the request presents the token correctly. OAuth providers
/// (openai-codex, claude-code) resolve a bearer-kind credential and must
/// authenticate with `authorization: Bearer`; every other provider — including
/// a missing credential (e.g. the keyless fake provider) — keeps the default
/// `x-api-key`-style API-key auth so existing callers are unchanged. Carries
/// no secret: the token still arrives via `StreamOptions::api_key`.
fn auth_method_for(config: &ProviderConfig) -> ocean_protocol::types::AuthMethod {
    match config
        .credential
        .as_ref()
        .map(|credential| &credential.kind)
    {
        Some(ocean_providers::CredentialKind::OAuthBearer) => {
            ocean_protocol::types::AuthMethod::Bearer
        }
        _ => ocean_protocol::types::AuthMethod::ApiKey,
    }
}

/// File under `config_dir` that remembers the last qualified provider/model route,
/// so the daemon resumes on it across restarts instead of snapping back to a
/// hardcoded default.
const LAST_MODEL_FILE: &str = "last_model";

/// Persist the operator's current provider/model route (best-effort; a write failure is
/// logged, never fatal — losing the hint just falls back to the default).
fn persist_last_model(config_dir: &std::path::Path, model: &str) {
    let path = config_dir.join(LAST_MODEL_FILE);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(&path, model.trim()) {
        tracing::warn!(path = %path.display(), error = %e, "failed to persist last model");
    }
}

/// Read the last persisted model choice, if any. `None` on first run / unreadable.
fn load_last_model(config_dir: &std::path::Path) -> Option<String> {
    let raw = std::fs::read_to_string(config_dir.join(LAST_MODEL_FILE)).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// File under `config_dir` that remembers the operator's persisted YOLO default
/// (OCEAN-YOLO), so the daemon resumes the chosen permission-gating posture
/// across restarts instead of always falling back to the safe default. Mirrors
/// [`LAST_MODEL_FILE`]: a tiny plaintext file holding `true`/`false`.
const YOLO_PREF_FILE: &str = "yolo_pref";

fn load_legacy_yolo_pref(config_dir: &std::path::Path) -> Option<bool> {
    let raw = std::fs::read_to_string(config_dir.join(YOLO_PREF_FILE)).ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Three-state successor to [`YOLO_PREF_FILE`]. The old boolean file remains a
/// best-effort downgrade mirror; current binaries treat this file as authority.
const PERMISSION_MODE_PREF_FILE: &str = "permission_mode_pref";

fn load_permission_mode_file(config_dir: &std::path::Path) -> Option<PermissionMode> {
    let raw = std::fs::read_to_string(config_dir.join(PERMISSION_MODE_PREF_FILE)).ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "manual" | "always_ask" | "always-ask" => Some(PermissionMode::Manual),
        "automatic" | "auto" | "write" => Some(PermissionMode::Automatic),
        "skip_all" | "skip-all" | "yolo" => Some(PermissionMode::SkipAll),
        _ => None,
    }
}

/// Persist the legacy boolean preference for compatibility callers.
pub fn persist_yolo_pref(config_dir: &std::path::Path, enabled: bool) {
    let path = config_dir.join(YOLO_PREF_FILE);
    if let Err(error) = durable::replace(&path, if enabled { "true" } else { "false" }) {
        tracing::warn!(path = %path.display(), %error, "failed to persist yolo preference");
    }
}

/// Read the boolean compatibility view. Once a three-state preference exists,
/// derive the bool from that authoritative file so a failed/stale downgrade
/// mirror can never contradict the live daemon setting.
pub fn load_yolo_pref(config_dir: &std::path::Path) -> Option<bool> {
    load_permission_mode_file(config_dir)
        .map(|mode| mode == PermissionMode::SkipAll)
        .or_else(|| load_legacy_yolo_pref(config_dir))
}

/// Persist the daemon's authoritative global approval mode atomically. A write
/// error is returned to the settings endpoint instead of being reported as a
/// successful save. The legacy boolean file is a best-effort downgrade mirror;
/// current readers derive their boolean view from this authoritative mode file.
pub fn persist_permission_mode(
    config_dir: &std::path::Path,
    mode: PermissionMode,
) -> std::io::Result<()> {
    let path = config_dir.join(PERMISSION_MODE_PREF_FILE);
    durable::replace(&path, mode.as_str())?;
    persist_yolo_pref(config_dir, mode == PermissionMode::SkipAll);
    Ok(())
}

/// Read the saved three-state approval mode. A pre-upgrade `yolo_pref` is
/// migrated logically on read without rewriting it: `true` becomes `SkipAll`,
/// `false` becomes `Automatic`. No files means no explicit saved choice.
pub fn load_permission_mode(config_dir: &std::path::Path) -> Option<PermissionMode> {
    load_permission_mode_file(config_dir).or_else(|| {
        load_legacy_yolo_pref(config_dir).map(|enabled| {
            if enabled {
                PermissionMode::SkipAll
            } else {
                PermissionMode::Automatic
            }
        })
    })
}

/// The directory the daemon uses for its on-disk state (sessions, projects, and
/// the persistent-rooms SQLite DB). Resolved from `OCEAN_CONFIG_DIR`, then
/// `XDG_CONFIG_HOME/ocean-rs`, then `.config/ocean-rs` under HOME (or Windows
/// USERPROFILE), falling back to `./.ocean-rs`. Exposed so other crates (e.g. the daemon wiring `ocean-store`)
/// place their files alongside the agent's, under one config dir.
pub fn config_dir_from_env() -> PathBuf {
    ocean_providers::default_config_dir().unwrap_or_else(|| PathBuf::from(".ocean-rs"))
}

/// A language server relevant to a workspace, for the TUI `/lsp` surface: its
/// name, the extensions it owns, whether the project has its root marker, and
/// whether its binary is installed (`ready` = both, so a turn's `lsp` tool can
/// actually use it). Cheap + synchronous — pure filesystem + `$PATH` checks,
/// NO server spawn (live diagnostics stay the agent's `lsp` tool, which manages
/// the stateful server processes).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LspServerView {
    pub name: String,
    pub command: String,
    pub extensions: Vec<String>,
    /// The detected project root for this server, if its marker was found.
    pub root: Option<String>,
    /// The server's binary resolves on `$PATH`.
    pub binary_available: bool,
    /// Root marker present AND binary installed — usable this session.
    pub ready: bool,
}

/// List the language servers whose root markers are present in `cwd`'s tree,
/// with their install/ready state. Only servers relevant to the project (root
/// marker found) are returned, so `/lsp` shows "rust-analyzer: ready" or
/// "pyright: install pyright-langserver" rather than the whole builtin table.
pub fn lsp_servers(cwd: &std::path::Path) -> Vec<LspServerView> {
    ocean_lsp::SERVERS
        .iter()
        .filter_map(|def| {
            let root = ocean_lsp::servers::find_root(cwd, def.root_markers);
            // Skip servers whose markers aren't in this project at all.
            let root_str = root.as_ref().map(|p| p.display().to_string());
            root_str.as_ref()?;
            let binary_available = ocean_lsp::servers::binary_on_path(def.command);
            Some(LspServerView {
                name: def.name.to_string(),
                command: def.command.to_string(),
                extensions: def.extensions.iter().map(|s| s.to_string()).collect(),
                ready: binary_available,
                binary_available,
                root: root_str,
            })
        })
        .collect()
}

fn should_strip_assistant_thinking(provider: &ProviderId, model: &str) -> bool {
    // Codex and current OpenAI API routes preserve encrypted Responses items.
    // The shared collector stores them in thinking_signature and MUST get
    // them back to replay them — stripping here is what degenerated gpt-5.x
    // into malformed tool calls across tool rounds. The codex encoder itself
    // drops any thinking block that isn't its own marked reasoning item, so the
    // cross-provider privacy drop still holds on that route.
    matches!(
        provider,
        ProviderId::OpenAiCompatible
            | ProviderId::MiniMax
            | ProviderId::Ollama
            | ProviderId::LlamaCpp
            | ProviderId::Mesh
    ) || (*provider == ProviderId::OpenAi && !ocean_providers::openai_uses_responses(model))
        || (*provider == ProviderId::Kimi && model != "kimi-k3")
}

/// Drop stored reasoning that the encoders never send, so that it does not
/// count against the context window. DeepSeek's goes only to DeepSeek and only
/// with thinking on, and DeepSeek never receives another provider's.
fn strip_unsent_thinking(
    provider: &ProviderId,
    level: Option<ocean_protocol::ThinkingLevel>,
    messages: &mut [Message],
) {
    let to_deepseek = *provider == ProviderId::DeepSeek;
    let thinking_off = level == Some(ocean_protocol::ThinkingLevel::Off);
    for message in messages {
        let Message::Assistant(row) = &*message else {
            continue;
        };
        let from_deepseek = row.provider == "deepseek";
        if from_deepseek != to_deepseek || (to_deepseek && thinking_off) {
            strip_assistant_thinking_content(std::slice::from_mut(message));
        }
    }
}

fn strip_assistant_thinking_content(messages: &mut [Message]) {
    for message in messages {
        if let Message::Assistant(assistant) = message {
            assistant
                .content
                .retain(|content| !matches!(content, Content::Thinking { .. }));
        }
    }
}

/// Max messages we persist per session. The agent loop trims per-send to the
/// model's context window, but the stored transcript is reloaded in full at the
/// start of every future turn — so without a stored cap a long-lived session
/// reloads an ever-growing history and re-pays for it on every turn. Keep the
/// most recent messages; this is a hard bound on session file size and reload
/// cost, well above what any single coherent task needs.
const MAX_SESSION_MESSAGES: usize = 200;

/// Wall-clock bound on the operator-invoked `compact_session` model call — the
/// same budget as one provider round in a real turn
/// (`ocean_runtime::types::AgentConfig::DEFAULT_TURN_TIMEOUT_SECS`).
const COMPACT_TIMEOUT_SECS: u64 = 300;

/// Operator compaction keeps at most this many most-recent messages verbatim.
const COMPACT_PROTECT_MAX_MESSAGES: usize = 20;

/// Index where operator compaction (`compact_session`) splits the transcript:
/// `messages[..split]` is replaced by the model summary, `messages[split..]`
/// is the protected recent window kept verbatim. `0` means nothing would be
/// elided (the whole transcript fits the protected window — compaction is a
/// no-op).
///
/// The window is bounded by BOTH [`COMPACT_PROTECT_MAX_MESSAGES`] and 20% of
/// the model context window (by the shared [`estimate_tokens`] heuristic),
/// whichever is tighter — except the newest message, which is always
/// protected (mirroring `trim_to_context_window`'s always-keep-last rule).
/// The window never BEGINS on a `ToolResult`: a result whose originating
/// assistant tool call was elided into the summary would be provider-invalid
/// (Anthropic/OpenAI both 400 on an orphan result), so leading orphans are
/// pushed out of the window and into the summarized region — the same
/// direction `trim_to_context_window` resolves the split-pair hazard.
fn compact_protected_split(messages: &[Message], context_window: u32) -> usize {
    if messages.is_empty() {
        return 0;
    }
    let protect_tokens = (context_window as usize) / 5;
    let mut kept_tokens = 0usize;
    let mut start = messages.len();
    for (idx, msg) in messages.iter().enumerate().rev() {
        if messages.len() - idx > COMPACT_PROTECT_MAX_MESSAGES {
            break;
        }
        let cost = estimate_message_tokens(msg);
        let is_last = idx == messages.len() - 1;
        if !is_last && kept_tokens + cost > protect_tokens {
            break;
        }
        kept_tokens += cost;
        start = idx;
    }
    // Never start the protected window on an orphan tool result.
    while start < messages.len() && matches!(messages[start], Message::ToolResult(_)) {
        start += 1;
    }
    start
}

/// Marker replacing an elided tool-result body during compaction. Tells the
/// model exactly what happened and how to recover, instead of silently
/// vanishing content it may reference.
const COMPACTION_MARKER: &str =
    "[old tool output elided to keep this session inside its token budget; \
     re-run the tool if you need it]";

/// Rough token estimate for a plain value: serialized JSON length / 4. It has
/// no picture rule, so history messages use [`estimate_message_tokens`].
#[cfg(test)]
fn estimate_tokens<T: serde::Serialize>(value: &T) -> usize {
    serde_json::to_string(value).map(|s| s.len()).unwrap_or(0) / 4
}

/// Token estimate for one history message. Each picture counts at what it
/// really costs (the runtime's `image_tokens` rule), not its base64 length;
/// assistant thinking still counts as the JSON count does.
fn estimate_message_tokens(message: &Message) -> usize {
    estimate_with_images(message, true, true)
}

/// Threshold-based, cache-stable compaction of stored session history.
///
/// Trigger: estimated history tokens exceed 50% of the model's context window.
/// Action: walk newest → oldest reserving a PROTECTED window (20% of the model
/// window) of most-recent messages kept verbatim; every `ToolResult` OLDER than
/// the protected window has its content replaced by [`COMPACTION_MARKER`].
/// Tool-call/result pairing is untouched (the result message stays, only its
/// body shrinks), so the transcript remains provider-valid by construction.
///
/// Why elide-only (no summarize, no drop): tool results dominate transcript
/// tokens by an order of magnitude, eliding is deterministic (no LLM call on
/// the turn's critical path), and idempotent — an already-elided result is
/// tiny and skipped, so re-running compaction as the protected window slides
/// forward only touches results that newly aged out. The messages BEFORE the
/// newly-elided region are byte-identical across turns, which is what keeps
/// the provider prompt-cache prefix warm. The runtime's per-request
/// `trim_to_context_window` remains the hard floor beneath this.
///
/// Returns how many tool results were elided this pass.
fn compact_history(messages: &mut [Message], context_window: u32) -> usize {
    let window = context_window as usize;
    let trigger = window / 2;
    let protect = window / 5;

    let total: usize = messages.iter().map(estimate_message_tokens).sum();
    if total <= trigger {
        return 0;
    }

    // Find the protection boundary: the oldest index whose suffix (newest
    // messages) still fits the protected budget. Everything before it is
    // eligible for elision.
    let mut kept = 0usize;
    let mut boundary = 0usize;
    for (idx, msg) in messages.iter().enumerate().rev() {
        kept += estimate_message_tokens(msg);
        if kept > protect {
            boundary = idx + 1;
            break;
        }
    }

    let mut elided = 0usize;
    for msg in &mut messages[..boundary] {
        if let Message::ToolResult(tr) = msg {
            // Skip results that are already tiny (incl. previously-elided
            // ones) — rewriting them would churn bytes for no savings.
            let body: usize = tr
                .content
                .iter()
                .filter_map(|c| c.as_text())
                .map(str::len)
                .sum();
            let has_non_text = tr.content.iter().any(|c| c.as_text().is_none());
            if body > COMPACTION_MARKER.len() * 2 || has_non_text {
                tr.content = vec![Content::text(COMPACTION_MARKER)];
                elided += 1;
            }
        }
    }
    elided
}

fn replace_capped_session_history(
    session: &mut session::Session,
    messages: Vec<Message>,
    accepted_user_boundary: Option<usize>,
) {
    let original_len = messages.len();
    session.messages = cap_session_history(messages);
    let dropped = original_len - session.messages.len();
    session.rows_dropped |= dropped > 0;
    if let Some(turn) = session.durable_turn.as_mut() {
        turn.accepted_user_boundary = accepted_user_boundary
            .and_then(|boundary| boundary.checked_sub(dropped))
            .filter(|boundary| *boundary > 0);
    }
}

fn cap_session_history(mut messages: Vec<Message>) -> Vec<Message> {
    if messages.len() <= MAX_SESSION_MESSAGES {
        return messages;
    }
    let drop = messages.len() - MAX_SESSION_MESSAGES;
    messages.drain(0..drop);
    // Don't let the kept history begin with an orphan tool-result whose
    // originating assistant ToolCall was just dropped — a provider would reject
    // it on the next turn's replay.
    while matches!(messages.first(), Some(Message::ToolResult(_))) {
        messages.remove(0);
    }
    messages
}

fn last_assistant_text(messages: &[Message]) -> Option<String> {
    messages.iter().rev().find_map(|message| match message {
        Message::Assistant(assistant) => {
            let text = assistant
                .content
                .iter()
                .filter_map(|content| match content {
                    Content::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("");
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    })
}

mod session;
#[cfg(test)]
mod tests {
    mod client_names;
    mod context_checkpoint;
    #[cfg(unix)]
    mod search_engine;
    mod session_goal;
    mod session_inspect;
    #[cfg(unix)]
    mod turn_hooks;
    #[cfg(unix)]
    mod web_search;

    use super::*;

    struct NamedTool(&'static str);
    #[async_trait]
    impl ocean_runtime::AgentTool for NamedTool {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "test tool"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({})
        }
        async fn execute(
            &self,
            _id: &str,
            _args: Value,
        ) -> std::result::Result<ocean_runtime::AgentToolResult, String> {
            Ok(ocean_runtime::AgentToolResult::text(""))
        }
    }
    fn tool(name: &'static str) -> SharedTool {
        Arc::new(NamedTool(name))
    }

    /// TASK-65 cross-crate guard: ocean-agent's display strip
    /// (`strip_surface_switch_notice` in `session/mod.rs`) anchors on this exact
    /// lead-in and `]\n` terminator to peel the Fix-3 surface-switch notice out of
    /// transcript projections. Keep the two literals in sync — if the notice text
    /// changes, the display strip silently stops matching and the whole preamble
    /// leaks into the user bubble again (the original operator-reported defect).
    /// Mirrors `folder_agent_block_anchors_display_strip_marker` in ocean-daemon.
    #[test]
    fn surface_switch_notice_anchors_display_strip_marker() {
        let notice = compose_surface_switch_notice("WEB", "TUI");
        // The exact rigid lead-in the stripper anchors on, up to the variable flag.
        assert!(notice.starts_with("[surface switch: the user is now messaging you via ["));
        // Single-line notice bounded by the stripper's `]\n` terminator.
        assert!(notice.ends_with("]\n"));
        // The only `]\n` is the terminator, so the first one cleanly bounds the
        // notice regardless of the {flag}/{from} pair — the internal `[WEB]`/`[TUI]`
        // brackets are followed by a space or `(`, never a newline.
        assert_eq!(notice.matches("]\n").count(), 1);
    }

    #[test]
    fn with_agent_model_filters_empty_and_defers_to_explicit() {
        let p = |perm| PromptControl::new(perm);
        let perm: Arc<dyn PermissionPolicy> = Arc::new(StaticPermissionPolicy {
            allow_mutating: false,
        });
        // A real model is kept; an empty/whitespace one is dropped to None.
        assert_eq!(
            p(perm.clone())
                .with_agent_model(Some("claude-opus-4-7".into()))
                .agent_model
                .as_deref(),
            Some("claude-opus-4-7")
        );
        assert!(p(perm.clone())
            .with_agent_model(Some("  ".into()))
            .agent_model
            .is_none());
        assert!(p(perm.clone()).with_agent_model(None).agent_model.is_none());
        // agent_model is independent of model_id (the explicit override); the
        // turn path prefers model_id and only falls to agent_model when it's None.
        let ctl = p(perm)
            .with_model_id(Some("explicit".into()))
            .with_agent_model(Some("agentmodel".into()));
        assert_eq!(ctl.model_id.as_deref(), Some("explicit"));
        assert_eq!(ctl.agent_model.as_deref(), Some("agentmodel"));
    }

    #[test]
    fn prompt_control_defaults_to_tools_enabled_and_without_tools_is_explicit() {
        let default = PromptControl::yolo(false);
        assert!(!default.tools_disabled);

        let disabled = PromptControl::yolo(true)
            .with_tool_allowlist(vec!["read".into()])
            .without_tools();
        assert!(disabled.tools_disabled);
        assert_eq!(
            disabled.tool_allowlist.as_deref(),
            Some(["read".into()].as_slice())
        );
    }

    #[test]
    fn prompt_control_harness_gates_default_off_and_apply_independently() {
        let default = PromptControl::yolo(false);
        assert!(!default.hashline_edits);
        assert!(!default.artifact_spill);
        assert!(!default.command_output_minimization);

        let profiled = PromptControl::yolo(false)
            .with_hashline_edits(true)
            .with_artifact_spill(true)
            .with_command_output_minimization(true);
        assert!(profiled.hashline_edits);
        assert!(profiled.artifact_spill);
        assert!(profiled.command_output_minimization);

        let web_like = PromptControl::yolo(false)
            .with_hashline_edits(false)
            .with_artifact_spill(true)
            .with_command_output_minimization(false);
        assert!(!web_like.hashline_edits);
        assert!(web_like.artifact_spill);
        assert!(!web_like.command_output_minimization);
    }

    #[test]
    fn narrow_tools_filters_and_refuses_unknown_names() {
        let all = || vec![tool("read"), tool("write"), tool("bash")];
        let names = |v: Vec<SharedTool>| -> Vec<String> {
            v.iter().map(|t| t.name().to_string()).collect()
        };

        // None / empty allowlist => no narrowing.
        assert_eq!(narrow_tools(all(), None).len(), 3);
        assert_eq!(narrow_tools(all(), Some(&[])).len(), 3);

        // A real allowlist narrows to the named tools.
        assert_eq!(
            names(narrow_tools(all(), Some(&["read".into(), "bash".into()]))),
            vec!["read", "bash"]
        );
        // No match never widens.
        assert!(narrow_tools(all(), Some(&["nonexistent".into()])).is_empty());

        let known = names(all()).into_iter().collect();
        let list = ["read".to_string(), "raed".to_string()];
        for allowlists in [[Some(&list[..]), None], [None, Some(&list[..])]] {
            let error = refuse_unknown_tools(Some("reader"), allowlists, &known).unwrap_err();
            assert_eq!(
                error.to_string(),
                r#"unknown_agent_tools: agent "reader" names unknown or unavailable tool(s) {"raed"}"#
            );
            assert!(!failover_eligible(&error));
        }
    }

    #[test]
    fn strict_named_agent_tool_ceiling_is_exact_and_fail_closed() {
        let all = || vec![tool("read"), tool("write"), tool("plugin__reader__read")];
        let names = |tools: Vec<SharedTool>| {
            tools
                .iter()
                .map(|tool| tool.name().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(apply_strict_tool_allowlist(all(), Some(&["read".into()]), false).unwrap()),
            ["read"]
        );
        for allow in [
            vec![],
            vec!["missing".into()],
            vec!["builtin:read".into()],
            vec!["read*".into()],
        ] {
            let error = apply_strict_tool_allowlist(all(), Some(&allow), false)
                .err()
                .unwrap();
            assert_eq!(error.to_string(), "required_named_agent_tools_unavailable");
            assert!(!failover_eligible(&error));
        }
        assert_eq!(
            apply_strict_tool_allowlist(all(), None, false)
                .unwrap()
                .len(),
            3
        );
        assert!(apply_strict_tool_allowlist(all(), Some(&[]), true)
            .unwrap()
            .is_empty());
    }

    struct StrictToolCaptureProvider(Arc<std::sync::Mutex<Vec<Vec<String>>>>);
    #[async_trait]
    impl ocean_protocol::Provider for StrictToolCaptureProvider {
        async fn stream(
            &self,
            _model: &ocean_protocol::Model,
            ctx: &ocean_protocol::Context,
            _options: &ocean_protocol::StreamOptions,
        ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
            self.0
                .lock()
                .unwrap()
                .push(ctx.tools.iter().map(|tool| tool.name.clone()).collect());
            Ok(Box::pin(futures::stream::iter(vec![Ok(
                ocean_protocol::AssistantMessageEvent::Done {
                    reason: ocean_protocol::StopReason::Stop,
                    message: scripted_assistant("done"),
                },
            )])))
        }
    }

    #[tokio::test]
    async fn strict_named_agent_real_loop_enforces_final_tools_before_provider() {
        for (allow, disabled, expected) in [
            (
                vec!["read".to_string()],
                false,
                Some(vec!["read".to_string()]),
            ),
            (
                vec!["late_allowed".to_string()],
                false,
                Some(vec!["late_allowed".to_string()]),
            ),
            (vec!["missing".to_string()], false, None),
            (vec!["read".to_string(), "missing".to_string()], false, None),
            (vec!["read".to_string()], true, Some(vec![])),
        ] {
            let config_dir = temp_config_dir("strict-named-agent-loop");
            let mut runtime = runtime_with_env(
                config_dir.clone(),
                provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
                Some(provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")])),
            );
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(
                StrictToolCaptureProvider(seen.clone()),
            )));
            let mut control = PromptControl::yolo(true)
                .with_strict_tool_allowlist(allow)
                .with_agent_name("reader")
                .with_extra_tools(vec![tool("late_allowed"), tool("late_forbidden")]);
            if disabled {
                control = control.without_tools();
            }
            let result = runtime
                .prompt(
                    PromptRequest {
                        prompt: "inspect".into(),
                        images: None,
                        request_id: None,
                        session_id: None,
                        create_if_missing: true,
                        max_turns: Some(1),
                        yolo: true,
                        cwd: config_dir.display().to_string(),
                        project_id: None,
                        client_type: None,
                        decision_token: None,
                    },
                    control,
                )
                .await;
            match expected {
                Some(tools) => {
                    assert!(result.ok, "{}", result.stderr);
                    assert_eq!(*seen.lock().unwrap(), vec![tools]);
                }
                None => {
                    assert!(!result.ok);
                    assert!(
                        result.stderr.contains(r#"agent "reader""#)
                            && result.stderr.contains(r#"{"missing"}"#),
                        "{}",
                        result.stderr
                    );
                    assert!(
                        seen.lock().unwrap().is_empty(),
                        "policy refusal must precede inference"
                    );
                    assert_eq!(
                        runtime.test_dispatch_attempts.lock().unwrap().len(),
                        1,
                        "policy refusal must not retry on a provider fallback"
                    );
                }
            }
            std::fs::remove_dir_all(config_dir).unwrap();
        }
    }

    /// The provider-visible context of each turn: (system prompt, text of every
    /// user message in the history sent with that turn).
    type SeenTurn = (String, Vec<String>);
    struct ContextCaptureProvider(Arc<std::sync::Mutex<Vec<SeenTurn>>>);
    #[async_trait]
    impl ocean_protocol::Provider for ContextCaptureProvider {
        async fn stream(
            &self,
            _model: &ocean_protocol::Model,
            ctx: &ocean_protocol::Context,
            _options: &ocean_protocol::StreamOptions,
        ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
            let users = ctx
                .messages
                .iter()
                .filter_map(|message| match message {
                    Message::User { content, .. } => Some(
                        content
                            .iter()
                            .filter_map(|c| c.as_text())
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ),
                    _ => None,
                })
                .collect();
            self.0
                .lock()
                .unwrap()
                .push((ctx.system_prompt.clone().unwrap_or_default(), users));
            Ok(Box::pin(futures::stream::iter(vec![Ok(
                ocean_protocol::AssistantMessageEvent::Done {
                    reason: ocean_protocol::StopReason::Stop,
                    message: scripted_assistant("done"),
                },
            )])))
        }
    }

    #[tokio::test]
    async fn turn_model_context_uses_the_selected_mesh_model_and_host() {
        let dir = tempfile::tempdir().unwrap();
        let env = provider_env(&[
            (
                "OCEAN_MESH_PEERS",
                "studio=http://studio.example.test/v1?token=private",
            ),
            (
                "OCEAN_LOCAL_CONTEXT_WINDOWS",
                r#"{"mesh/qwen4-uncensored:35b-a3b-q4km@studio":32768}"#,
            ),
        ]);
        let mut runtime = runtime_with_env(
            dir.path().to_path_buf(),
            provider_config(ProviderId::OpenAiCodex, "gpt-5.6-sol", true),
            Some(env),
        );
        let seen = Arc::new(std::sync::Mutex::new(Vec::<SeenTurn>::new()));
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(ContextCaptureProvider(
            seen.clone(),
        ))));
        let question = "what model are you and where do you run?";
        let mut req = prompt_req(question, None);
        req.cwd = dir.path().display().to_string();
        let response = runtime
            .prompt(
                req,
                PromptControl::yolo(false)
                    .without_tools()
                    .with_model_id(Some("qwen4-uncensored:35b-a3b-q4km@studio".into())),
            )
            .await;
        assert!(response.ok, "{}", response.stderr);

        let turns = seen.lock().unwrap();
        let [(system, users)] = turns.as_slice() else {
            panic!("expected one provider call");
        };
        assert!(system.contains(concat!(
            "Model: \"qwen4-uncensored:35b-a3b-q4km\"\n",
            "Provider route: mesh\n",
            "Mesh host: \"studio\"\n",
            "Endpoint host: \"studio.example.test\"\n",
        )));
        assert!(!system.contains("gpt-5.6-sol"));
        assert!(!system.contains("token=private"));
        assert_eq!(users, &[format!("[?] {question}")]);
    }

    /// Folder-as-agent rules ride in the system prompt, rebuilt every turn, and
    /// never in the user message: present on turn 1, absent from every user
    /// message on turn 2+ (while still in force), a changed rules file reaches
    /// the next turn, and a fresh session after a rollover starts with them.
    #[tokio::test]
    async fn folder_agent_instructions_are_system_context_not_user_text() {
        const RULES: &str = "# Foreman\n\nRule one.\n\nRule two.";
        const RULES_V2: &str = "# Foreman\n\nRule one, edited on disk.";
        let config_dir = temp_config_dir("folder-agent-system-context");
        let mut runtime = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
            Some(provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")])),
        );
        let seen = Arc::new(std::sync::Mutex::new(Vec::<SeenTurn>::new()));
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(ContextCaptureProvider(
            seen.clone(),
        ))));
        let request = |prompt: &str, session_id: Option<SessionId>| PromptRequest {
            prompt: prompt.into(),
            images: None,
            request_id: None,
            session_id,
            create_if_missing: session_id.is_none(),
            max_turns: Some(1),
            yolo: true,
            cwd: config_dir.display().to_string(),
            project_id: None,
            client_type: Some("factory-console".into()),
            decision_token: None,
        };
        let control = |rules: &str| {
            PromptControl::yolo(true)
                .without_tools()
                .with_agent_instructions(Some(rules.to_string()))
        };
        let framed = |rules: &str| {
            format!("[folder-agent instructions]\n{rules}\n[end folder-agent instructions]\n")
        };

        // Turn 1 of a session.
        let first = runtime.prompt(request("hello", None), control(RULES)).await;
        assert!(first.ok, "{}", first.stderr);
        let session = first.session_id.expect("session minted");
        // Turn 2 and turn 3 of the same session; the rules file changes before turn 3.
        let second = runtime
            .prompt(request("status?", Some(session)), control(RULES))
            .await;
        assert!(second.ok, "{}", second.stderr);
        let third = runtime
            .prompt(request("and now?", Some(session)), control(RULES_V2))
            .await;
        assert!(third.ok, "{}", third.stderr);
        // Rollover: the chat moves to a fresh session.
        let rolled = runtime
            .prompt(request("after rollover", None), control(RULES))
            .await;
        assert!(rolled.ok, "{}", rolled.stderr);
        assert_ne!(rolled.session_id, Some(session));
        // A turn that names no agent carries no folder-agent layer.
        let plain = runtime
            .prompt(
                request("plain", None),
                PromptControl::yolo(true).without_tools(),
            )
            .await;
        assert!(plain.ok, "{}", plain.stderr);

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 5, "one provider call per turn");
        assert!(!seen[4].0.contains("[folder-agent instructions]"));
        let rules_in_user_text = |turn: &SeenTurn| {
            turn.1.iter().any(|text| {
                text.contains("[folder-agent instructions]") || text.contains("Rule one")
            })
        };
        // Turn 1: rules in force (system), not in the user message.
        assert!(
            seen[0].0.contains(&framed(RULES)),
            "turn 1 system: {}",
            seen[0].0
        );
        assert!(
            !rules_in_user_text(&seen[0]),
            "turn 1 users: {:?}",
            seen[0].1
        );
        // Turn 2+: still in force, never in any user message of the history.
        assert!(seen[1].0.contains(&framed(RULES)));
        assert!(
            !rules_in_user_text(&seen[1]),
            "turn 2 users: {:?}",
            seen[1].1
        );
        // A changed rules file reaches the next turn, replacing (not stacking on) the old one.
        assert!(seen[2].0.contains(&framed(RULES_V2)));
        assert!(!seen[2].0.contains("Rule two."));
        assert!(!rules_in_user_text(&seen[2]));
        // First turn after rollover: rules present again.
        assert!(
            seen[3].0.contains(&framed(RULES)),
            "rollover system: {}",
            seen[3].0
        );
        assert_eq!(seen[3].1.len(), 1, "fresh session history");
        assert!(!rules_in_user_text(&seen[3]));
        // Exactly one copy per request, and nothing in the persisted transcript.
        assert!(seen[..4]
            .iter()
            .all(|t| t.0.matches("[folder-agent instructions]").count() == 1));
        // The persisted transcript (what every later turn of the session replays)
        // holds all three user turns, and none of them carries the rules.
        let saved = session::load(&runtime.config_dir, session).unwrap();
        let saved_users: Vec<String> = saved
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::User { content, .. } => {
                    Some(content.iter().filter_map(|c| c.as_text()).collect())
                }
                _ => None,
            })
            .collect();
        assert_eq!(saved_users.len(), 3, "{saved_users:?}");
        assert!(saved_users.iter().all(
            |text| !text.contains("[folder-agent instructions]") && !text.contains("Rule one")
        ));

        std::fs::remove_dir_all(config_dir).unwrap();
    }

    #[tokio::test]
    async fn tool_discovery_uses_final_named_agent_and_profile_ceiling() {
        struct SearchProvider(Arc<std::sync::Mutex<Vec<ocean_protocol::Context>>>);
        #[async_trait]
        impl ocean_protocol::Provider for SearchProvider {
            async fn stream(
                &self,
                _model: &ocean_protocol::Model,
                ctx: &ocean_protocol::Context,
                _options: &ocean_protocol::StreamOptions,
            ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
                let mut contexts = self.0.lock().unwrap();
                contexts.push(ctx.clone());
                let mut message = scripted_assistant("done");
                if contexts.len() == 1 {
                    message.content = ["indexed", "lsp"]
                        .map(|query| Content::ToolCall {
                            id: query.into(),
                            name: "search_tools".into(),
                            arguments: serde_json::json!({"query": query}),
                            thought_signature: None,
                        })
                        .to_vec();
                    message.stop_reason = ocean_protocol::StopReason::ToolUse;
                }
                Ok(Box::pin(futures::stream::iter([Ok(
                    ocean_protocol::AssistantMessageEvent::Done {
                        reason: message.stop_reason,
                        message,
                    },
                )])))
            }
        }

        let mut runtime = provider_refusal_runtime("tool-discovery-ceiling", provider_env(&[]));
        let contexts = Arc::new(std::sync::Mutex::new(Vec::new()));
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(SearchProvider(
            contexts.clone(),
        ))));
        let allowed = [
            "indexed_alfa",
            "indexed_bravo",
            "indexed_charlie",
            "indexed_delta",
            "indexed_echo",
            "indexed_foxtrot",
            "indexed_golf",
            "indexed_hotel",
            "indexed_india",
        ];
        let extra_tools = allowed
            .into_iter()
            .chain(["indexed_aaa_denied"])
            .map(tool)
            .collect();
        let ceiling = allowed
            .into_iter()
            .chain(["read", "lsp"])
            .map(str::to_owned)
            .collect();
        let result = runtime
            .prompt(
                provider_refusal_prompt(&runtime),
                PromptControl::yolo(true)
                    .with_code_intelligence(false)
                    .with_strict_tool_allowlist(ceiling)
                    .with_extra_tools(extra_tools),
            )
            .await;
        assert!(result.ok, "{}", result.stderr);
        let contexts = contexts.lock().unwrap();
        let [first, second] = contexts.as_slice() else {
            panic!("expected search and response rounds");
        };
        assert_eq!(
            first
                .tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["search_tools", "read"]
        );
        assert_eq!(
            second.tools[2..]
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            allowed[..8],
        );
        let results: Vec<Value> = second
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::ToolResult(result) => {
                    Some(serde_json::from_str(result.content[0].as_text().unwrap()).unwrap())
                }
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["matches"].as_array().unwrap().len(), 8);
        assert_eq!(results[1]["matches"], serde_json::json!([]));
        std::fs::remove_dir_all(&runtime.config_dir).unwrap();
    }

    #[tokio::test]
    async fn prompt_control_command_output_minimization_propagates_and_keeps_raw_history() {
        struct ContextRecorder(Arc<std::sync::Mutex<Vec<SessionContext>>>);
        #[async_trait]
        impl CapabilityProvider for ContextRecorder {
            fn id(&self) -> &str {
                "test-context-recorder"
            }
            async fn tools(&self, ctx: &SessionContext) -> Vec<SharedTool> {
                self.0.lock().unwrap().push(ctx.clone());
                Vec::new()
            }
        }
        struct MinimizationProvider(Arc<std::sync::Mutex<Vec<ocean_protocol::Context>>>, bool);
        #[async_trait]
        impl ocean_protocol::Provider for MinimizationProvider {
            async fn stream(
                &self,
                _: &ocean_protocol::Model,
                ctx: &ocean_protocol::Context,
                _: &ocean_protocol::StreamOptions,
            ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
                let mut contexts = self.0.lock().unwrap();
                contexts.push(ctx.clone());
                let mut message = scripted_assistant("done");
                if self.1 && contexts.len() == 1 {
                    message.content = vec![Content::ToolCall {
                        id: "call_git_log".into(),
                        name: "bash".into(),
                        arguments: serde_json::json!({ "argv": ["git", "log"] }),
                        thought_signature: None,
                    }];
                    message.stop_reason = ocean_protocol::StopReason::ToolUse;
                }
                Ok(Box::pin(futures::stream::iter([Ok(
                    ocean_protocol::AssistantMessageEvent::Done {
                        reason: message.stop_reason,
                        message,
                    },
                )])))
            }
        }

        let mut runtime =
            provider_refusal_runtime("command-output-minimization-m2c", provider_env(&[]));
        let workspace = runtime.config_dir.join("workspace");
        assert!(std::process::Command::new("git")
            .arg("init")
            .current_dir(&workspace)
            .status()
            .unwrap()
            .success());
        for i in 0..8 {
            let msg = format!("commit subject {i:02}\n\nVerbose body line for fixture {i:02}.");
            assert!(std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=Ocean Minimizer Test",
                    "-c",
                    "user.email=minimizer-test@example.com",
                    "commit",
                    "--allow-empty",
                    "-m",
                    &msg,
                ])
                .current_dir(&workspace)
                .status()
                .unwrap()
                .success());
        }

        let observed_ctxs = Arc::new(std::sync::Mutex::new(Vec::new()));
        runtime.capabilities = Arc::new(CapabilityRegistry::new(vec![
            Arc::new(BuiltinProvider::with_artifact_state(&runtime.config_dir)),
            Arc::new(ContextRecorder(observed_ctxs.clone())),
        ]));

        // 1. Enabled with artifact_spill: propagates into SessionContext, offers
        //    argv-mode bash, sends minimized provider-only projection with
        //    `read artifact://<id>` recovery footer, while live events and
        //    persisted session history keep the raw git log output unmodified.
        let enabled_contexts = Arc::new(std::sync::Mutex::new(Vec::new()));
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(MinimizationProvider(
            enabled_contexts.clone(),
            true,
        ))));
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let req = provider_refusal_prompt(&runtime);
        let session_id = req.session_id.expect("session id");
        let res = runtime
            .prompt(
                req,
                PromptControl::yolo(true)
                    .with_artifact_spill(true)
                    .with_command_output_minimization(true)
                    .with_event_sink(event_tx),
            )
            .await;
        assert!(res.ok, "{}", res.stderr);

        let ctx0 = observed_ctxs.lock().unwrap()[0].clone();
        assert!(ctx0.command_output_minimization && ctx0.artifacts);
        assert_eq!(
            ctx0.session_id.as_deref(),
            Some(session_id.to_string().as_str())
        );

        let contexts = enabled_contexts.lock().unwrap();
        let [first, second] = contexts.as_slice() else {
            panic!("expected 2 rounds, got {}", contexts.len());
        };
        let bash_argv = |ctx: &ocean_protocol::Context| {
            ctx.tools
                .iter()
                .find(|t| t.name == "bash")
                .unwrap()
                .parameters["properties"]["argv"]
                .clone()
        };
        assert!(bash_argv(first).is_object());
        let first_tool_text = |msgs: &[Message]| {
            msgs.iter()
                .find_map(|m| match m {
                    Message::ToolResult(tr) => tr.content[0].as_text().map(str::to_owned),
                    _ => None,
                })
                .expect("bash ToolResult")
        };
        let provider_text = first_tool_text(&second.messages);
        assert!(
            provider_text.contains("[output minimized:")
                && provider_text.contains("full output: read artifact://"),
            "unexpected provider projection:\n{provider_text}"
        );

        let mut live_text = None;
        while let Ok(ev) = event_rx.try_recv() {
            if let AgentEvent::ToolExecutionEnd {
                tool_name, content, ..
            } = ev
            {
                if tool_name == "bash" {
                    live_text = content[0].as_text().map(str::to_owned);
                }
            }
        }
        let live_text = live_text.expect("live ToolExecutionEnd");
        assert!(!live_text.contains("[output minimized:"));
        assert!(live_text.contains("Author: Ocean Minimizer Test <minimizer-test@example.com>"));

        let saved = session::load(&runtime.config_dir, session_id).unwrap();
        let saved_text = first_tool_text(&saved.messages);
        assert_eq!(saved_text, live_text);
        assert_ne!(saved_text, provider_text);

        // 2. M2 invariant: command_output_minimization(true) without artifact_spill
        //    propagates into SessionContext while keeping argv-mode minimization off.
        let no_artifacts = Arc::new(std::sync::Mutex::new(Vec::new()));
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(MinimizationProvider(
            no_artifacts.clone(),
            false,
        ))));
        let res = runtime
            .prompt(
                provider_refusal_prompt(&runtime),
                PromptControl::yolo(true)
                    .with_artifact_spill(false)
                    .with_command_output_minimization(true),
            )
            .await;
        assert!(res.ok, "{}", res.stderr);
        let ctx1 = observed_ctxs.lock().unwrap()[1].clone();
        assert!(ctx1.command_output_minimization && !ctx1.artifacts);
        assert!(bash_argv(&no_artifacts.lock().unwrap()[0]).is_null());

        std::fs::remove_dir_all(&runtime.config_dir).unwrap();
    }

    #[tokio::test]
    async fn serving_route_system_prompt_follows_fallback_and_session_switch() {
        let mut runtime = provider_refusal_runtime(
            "serving-route-fallback",
            provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-tool")]),
        );
        runtime
            .test_dispatch_status
            .insert(ProviderId::Google.as_str(), 503);
        let seen = Arc::new(std::sync::Mutex::new(Vec::<SeenTurn>::new()));
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(ContextCaptureProvider(
            seen.clone(),
        ))));
        let response = runtime
            .prompt(
                provider_refusal_prompt(&runtime),
                PromptControl::yolo(false).without_tools(),
            )
            .await;
        assert!(response.ok, "{}", response.stderr);
        let session_id = response.session_id.expect("session id");
        runtime
            .set_session_model(session_id, "fake-surface".into(), "fake".into())
            .await
            .unwrap()
            .expect("session model updated");
        let mut next = provider_refusal_prompt(&runtime);
        next.session_id = Some(session_id);
        next.create_if_missing = false;
        let config = runtime
            .session_model_config_optional(session_id)
            .unwrap()
            .expect("session model config");
        let response = runtime
            .prompt(
                next,
                PromptControl::yolo(false)
                    .without_tools()
                    .with_model_id(Some(config.model_spec())),
            )
            .await;
        assert!(response.ok, "{}", response.stderr);

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[0]
            .0
            .contains("You are running on fake-tool (provider fake)."));
        assert!(!seen[0].0.contains("(provider google)"));
        assert!(seen[1]
            .0
            .contains("You are running on fake-surface (provider fake)."));
        assert!(!seen[1].0.contains("fake-tool"));
        std::fs::remove_dir_all(&runtime.config_dir).unwrap();
    }

    #[tokio::test]
    async fn strict_named_agent_ceiling_survives_provider_fallback() {
        let mut runtime = provider_refusal_runtime(
            "strict-agent-fallback",
            provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-tool")]),
        );
        runtime
            .test_dispatch_status
            .insert(ProviderId::Google.as_str(), 503);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(
            StrictToolCaptureProvider(seen.clone()),
        )));
        let result = runtime
            .prompt(
                provider_refusal_prompt(&runtime),
                PromptControl::yolo(false)
                    .with_strict_tool_allowlist(vec!["read".into()])
                    .with_extra_tools(vec![tool("late_forbidden")]),
            )
            .await;
        assert!(result.ok, "{}", result.stderr);
        assert_eq!(*seen.lock().unwrap(), vec![vec!["read".to_string()]]);
        assert_eq!(
            *runtime.test_dispatch_attempts.lock().unwrap(),
            [ProviderId::Google.as_str(), ProviderId::Fake.as_str()]
        );
        std::fs::remove_dir_all(&runtime.config_dir).unwrap();
    }

    #[tokio::test]
    async fn strict_named_agent_subprocess_refusal_precedes_dispatch_and_persistence() {
        let config_dir = temp_config_dir("strict-agent-subprocess");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
        );
        let cap = agentdir::SubprocessCapability {
            name: Some("must-not-start".into()),
            command: "must-not-start".into(),
            args: vec![],
            cwd: None,
            env: Default::default(),
        };
        let result = runtime
            .prompt(
                PromptRequest {
                    prompt: "inspect".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: Some(1),
                    yolo: true,
                    cwd: config_dir.display().to_string(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(true)
                    .with_strict_tool_allowlist(vec!["read".into()])
                    .with_agent_capabilities(config_dir.clone(), vec![cap]),
            )
            .await;
        assert!(!result.ok);
        assert!(result
            .stderr
            .contains("required_named_agent_subprocess_unsupported"));
        assert!(runtime.test_dispatch_attempts.lock().unwrap().is_empty());
        assert!(runtime.list_sessions(None).unwrap().is_empty());
        assert!(
            !config_dir.exists(),
            "refusal must not create runtime storage"
        );
    }

    #[test]
    fn immutable_authority_snapshot_is_fail_closed_and_provider_bound() {
        assert!(!capability_authorizes_tool(&[], "read"));
        assert!(capability_authorizes_tool(&["builtin:read".into()], "read"));
        assert!(capability_authorizes_tool(
            &["subprocess:git".into()],
            "plugin__git__status"
        ));
        assert!(!capability_authorizes_tool(
            &["subprocess:git".into()],
            "plugin__github__status"
        ));
        assert!(!capability_authorizes_tool(
            &["mcp:docs".into()],
            "mcp__docs_admin__read"
        ));

        let control = PromptControl::yolo(false)
            .with_authorized_capabilities(Vec::new())
            .without_operator_memory();
        assert_eq!(control.authorized_capabilities, Some(Vec::new()));
        assert!(matches!(control.memory, PromptMemory::Disabled));
    }

    struct TestRoomMemoryAdmission(&'static str);

    impl RoomMemoryAdmission for TestRoomMemoryAdmission {
        fn admitted_room_key(&self) -> &str {
            self.0
        }
    }

    struct TestRoomHistoryAdmission;

    impl RoomHistoryAdmission for TestRoomHistoryAdmission {
        fn admitted_room_key(&self) -> &str {
            "exact-room"
        }

        fn admitted_agent_member_id(&self) -> &str {
            "exact-agent"
        }

        fn admitted_generation(&self) -> u64 {
            9
        }
    }

    struct EmptyRoomHistorySource;

    #[async_trait]
    impl RoomHistorySource for EmptyRoomHistorySource {
        async fn page(
            &self,
            _scope: &RoomHistoryScope,
            _request: RoomHistoryRequest,
        ) -> Result<RoomHistoryPage, RoomHistorySourceError> {
            Ok(RoomHistoryPage {
                rows: Vec::new(),
                has_more: false,
            })
        }
    }

    fn admitted_room_history() -> AdmittedRoomHistory {
        let runtime = runtime(
            temp_config_dir("room-history-authority"),
            provider_config(ProviderId::OpenAi, "test-model", true),
        );
        runtime
            .admit_room_history(&TestRoomHistoryAdmission, Arc::new(EmptyRoomHistorySource))
            .unwrap()
    }

    #[test]
    fn room_history_is_post_intersection_opt_in_and_without_tools_is_stronger() {
        let names = |tools: Vec<SharedTool>| {
            tools
                .iter()
                .map(|tool| tool.name().to_string())
                .collect::<Vec<_>>()
        };
        let history = admitted_room_history();

        let ordinary = apply_admitted_room_tools(
            vec![tool("read"), tool("room_history")],
            None,
            &PromptMemory::Operator,
            None,
            None,
            None,
            None,
            false,
        );
        assert_eq!(names(ordinary), vec!["read"]);

        let recent = apply_admitted_room_tools(
            vec![tool("read")],
            Some(&[]),
            &PromptMemory::Disabled,
            None,
            None,
            None,
            None,
            false,
        );
        assert!(recent.is_empty());

        let durable_history = apply_admitted_room_tools(
            vec![tool("read")],
            Some(&[]),
            &PromptMemory::Disabled,
            Some(&history),
            None,
            None,
            None,
            false,
        );
        assert_eq!(names(durable_history), vec!["room_history"]);

        let room_only = PromptControl::yolo(false).with_room_history(history.clone());
        assert!(matches!(room_only.memory, PromptMemory::Disabled));

        let control = PromptControl::yolo(false)
            .with_authorized_capabilities(Vec::new())
            .without_operator_memory()
            .with_room_history(history.clone())
            .without_tools();
        assert!(control.room_history.is_some());
        let disabled = apply_admitted_room_tools(
            vec![tool("read")],
            control.authorized_capabilities.as_deref(),
            &control.memory,
            control.room_history.as_ref(),
            control.room_resources.as_ref(),
            control.room_mail.as_ref(),
            control.room_turn_tools.as_ref(),
            control.tools_disabled,
        );
        assert!(disabled.is_empty());
    }

    #[test]
    fn room_voice_tools_are_opaque_post_intersection_and_without_tools_wins() {
        let voice = AdmittedRoomTurnTools::from_admission(
            &TestRoomHistoryAdmission,
            vec![tool("room_post_update"), tool("room_ask")],
        )
        .unwrap();
        assert!(AdmittedRoomTurnTools::from_admission(
            &TestRoomHistoryAdmission,
            vec![tool("write")]
        )
        .is_err());
        assert!(AdmittedRoomTurnTools::from_admission(
            &TestRoomHistoryAdmission,
            vec![tool("room_ask"), tool("room_ask")]
        )
        .is_err());
        let tools = apply_admitted_room_tools(
            vec![tool("write"), tool("room_ask")],
            Some(&[]),
            &PromptMemory::Disabled,
            None,
            None,
            None,
            Some(&voice),
            false,
        );
        assert_eq!(
            tools.iter().map(|t| t.name()).collect::<Vec<_>>(),
            vec!["room_post_update", "room_ask"]
        );
        assert!(apply_admitted_room_tools(
            vec![tool("write")],
            Some(&[]),
            &PromptMemory::Disabled,
            None,
            None,
            None,
            Some(&voice),
            true
        )
        .is_empty());
    }

    /// #504: the grant-only outbound tools ride the same opaque handle. Their
    /// names are reserved, so an ambient provider offering `web_fetch` or
    /// `file_issue` is stripped and only the daemon-admitted tool survives.
    #[test]
    fn grant_only_room_turn_tools_share_the_opaque_handle_and_reserve_their_names() {
        let outbound = AdmittedRoomTurnTools::from_admission(
            &TestRoomHistoryAdmission,
            vec![
                tool("room_post_update"),
                tool("room_ask"),
                tool("file_issue"),
                tool("room_post"),
                tool("web_fetch"),
            ],
        )
        .unwrap();
        assert_eq!(
            outbound.tools.iter().map(|t| t.name()).collect::<Vec<_>>(),
            vec![
                "room_post_update",
                "room_ask",
                "file_issue",
                "room_post",
                "web_fetch"
            ]
        );
        // The ceiling grows with the reserved set, and still refuses a
        // duplicate or a foreign name.
        assert!(AdmittedRoomTurnTools::from_admission(
            &TestRoomHistoryAdmission,
            vec![
                tool("room_post_update"),
                tool("room_ask"),
                tool("file_issue"),
                tool("room_post"),
                tool("web_fetch"),
                tool("room_ask"),
            ]
        )
        .is_err());
        assert!(AdmittedRoomTurnTools::from_admission(
            &TestRoomHistoryAdmission,
            vec![tool("file_issue"), tool("write")]
        )
        .is_err());
        // An ambient provider offering a reserved name never survives the
        // intersection; the admitted handle is the only source of that tool.
        let tools = apply_admitted_room_tools(
            vec![
                tool("web_fetch"),
                tool("file_issue"),
                tool("agentsworld_retry_job"),
                tool("github_read"),
                tool("read"),
            ],
            None,
            &PromptMemory::Operator,
            None,
            None,
            None,
            Some(&outbound),
            false,
        );
        let names = tools.iter().map(|t| t.name()).collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                "read",
                "room_post_update",
                "room_ask",
                "file_issue",
                "room_post",
                "web_fetch"
            ]
        );
        assert_eq!(names.iter().filter(|n| **n == "web_fetch").count(), 1);
    }

    #[test]
    fn room_turn_tool_names_is_the_reserved_set() {
        assert_eq!(
            ROOM_TURN_TOOL_NAMES,
            [
                "room_post_update",
                "room_ask",
                "file_issue",
                "room_post",
                "web_fetch",
                "github_read",
                DEVICE_ACTION_TOOL,
                "agentsworld_status",
                "agentsworld_list_jobs",
                "agentsworld_job",
                "agentsworld_stop_job",
                "agentsworld_retry_job",
                "agentsworld_answer_job",
                "agentsworld_land_pr",
                "agentsworld_pause_all",
                "agentsworld_resume_all",
            ]
        );
    }

    /// Issue #526: `device_action` is a reserved name. An ambient provider
    /// cannot contribute it. The admitted handle can carry it alone or with
    /// the voice and outbound tools, even under an empty capability ceiling.
    #[test]
    fn device_action_is_reserved_and_rides_the_room_turn_handle() {
        assert!(AdmittedRoomTurnTools::from_admission(
            &TestRoomHistoryAdmission,
            vec![tool(DEVICE_ACTION_TOOL)],
        )
        .is_ok());
        assert!(AdmittedRoomTurnTools::from_admission(
            &TestRoomHistoryAdmission,
            vec![
                tool("room_post_update"),
                tool(DEVICE_ACTION_TOOL),
                tool(DEVICE_ACTION_TOOL)
            ],
        )
        .is_err());
        assert!(AdmittedRoomTurnTools::from_admission(
            &TestRoomHistoryAdmission,
            vec![
                tool("room_post_update"),
                tool("room_ask"),
                tool(DEVICE_ACTION_TOOL),
                tool("write")
            ],
        )
        .is_err());
        let granted = AdmittedRoomTurnTools::from_admission(
            &TestRoomHistoryAdmission,
            ROOM_TURN_TOOL_NAMES.into_iter().map(tool).collect(),
        )
        .unwrap();
        let tools = apply_admitted_room_tools(
            vec![tool("write"), tool(DEVICE_ACTION_TOOL)],
            Some(&[]),
            &PromptMemory::Disabled,
            None,
            None,
            None,
            Some(&granted),
            false,
        );
        // The ambient `device_action` is stripped; the admitted one survives.
        assert_eq!(
            tools.iter().map(|t| t.name()).collect::<Vec<_>>(),
            ROOM_TURN_TOOL_NAMES
        );
        assert!(apply_admitted_room_tools(
            vec![tool("write")],
            Some(&[]),
            &PromptMemory::Disabled,
            None,
            None,
            None,
            Some(&granted),
            true
        )
        .is_empty());
    }

    /// Issue #553: the mailbox readers are an opaque post-intersection handle.
    /// An ambient provider cannot contribute a reserved `room_mail_*` name, an
    /// admitted handle appends exactly its three read tools even under an empty
    /// capability ceiling, and `without_tools()` still wins.
    #[test]
    fn room_mail_tools_are_reserved_opaque_post_intersection_and_without_tools_wins() {
        struct EmptyMailSource;
        #[async_trait::async_trait]
        impl RoomMailSource for EmptyMailSource {
            async fn list_threads(
                &self,
                _scope: &RoomMailScope,
                _request: MailListRequest,
            ) -> Result<MailPage<MailThread>, RoomMailError> {
                Ok(MailPage {
                    items: Vec::new(),
                    has_more: false,
                })
            }

            async fn read_message(
                &self,
                _scope: &RoomMailScope,
                _message_id: &str,
            ) -> Result<MailMessage, RoomMailError> {
                Err(RoomMailError::NotFound)
            }

            async fn search(
                &self,
                _scope: &RoomMailScope,
                _request: MailSearchRequest,
            ) -> Result<MailPage<MailMessage>, RoomMailError> {
                Ok(MailPage {
                    items: Vec::new(),
                    has_more: false,
                })
            }
        }
        let names = |tools: Vec<SharedTool>| {
            tools
                .iter()
                .map(|tool| tool.name().to_string())
                .collect::<Vec<_>>()
        };
        let runtime = runtime(
            temp_config_dir("room-mail-authority"),
            provider_config(ProviderId::OpenAi, "test-model", true),
        );
        let mail = runtime
            .admit_room_mail(&TestRoomHistoryAdmission, Arc::new(EmptyMailSource))
            .unwrap();
        assert!(AdmittedRoomMail::from_admission(
            &TestRoomHistoryAdmission,
            Arc::new(EmptyMailSource)
        )
        .is_ok());

        // An ambient provider's reserved name is stripped, not admitted.
        let ambient = apply_admitted_room_tools(
            vec![tool("read"), tool("room_mail_read"), tool("room_mail_send")],
            None,
            &PromptMemory::Operator,
            None,
            None,
            None,
            None,
            false,
        );
        assert_eq!(names(ambient), vec!["read", "room_mail_send"]);

        // The admitted handle appends exactly its three readers under an empty
        // Phase 1 ceiling, alongside the history reader.
        let history = admitted_room_history();
        let admitted = apply_admitted_room_tools(
            vec![tool("read"), tool("room_mail_list")],
            Some(&[]),
            &PromptMemory::Disabled,
            Some(&history),
            None,
            Some(&mail),
            None,
            false,
        );
        assert_eq!(
            names(admitted),
            vec![
                "room_history",
                MAIL_LIST_TOOL,
                MAIL_READ_TOOL,
                MAIL_SEARCH_TOOL
            ]
        );
        assert_eq!(
            MAIL_TOOL_NAMES,
            [MAIL_LIST_TOOL, MAIL_READ_TOOL, MAIL_SEARCH_TOOL]
        );

        // No handle, no tools — an ordinary room turn never sees a mail tool.
        let control = PromptControl::yolo(false).with_room_history(history.clone());
        let mut bare = control.clone();
        bare.room_mail = None;
        assert!(bare.room_reader_tool_names().is_empty() == false);
        assert_eq!(bare.room_reader_tool_names(), vec!["room_history"]);

        // Attaching the handle turns operator memory off like the other Room
        // readers, and `without_tools()` is stronger than the handle.
        let control = PromptControl::yolo(false).with_room_mail(mail.clone());
        assert!(matches!(control.memory, PromptMemory::Disabled));
        let control = control.without_tools();
        let disabled = apply_admitted_room_tools(
            vec![tool("read")],
            control.authorized_capabilities.as_deref(),
            &control.memory,
            control.room_history.as_ref(),
            control.room_resources.as_ref(),
            control.room_mail.as_ref(),
            control.room_turn_tools.as_ref(),
            control.tools_disabled,
        );
        assert!(disabled.is_empty());
    }

    #[test]
    fn room_memory_requires_the_factory_and_sets_one_exclusive_mode() {
        let config_dir = temp_config_dir("room-memory-authority");
        std::fs::create_dir_all(&config_dir).unwrap();
        let mut runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::OpenAi, "test-model", true),
        );
        let admission = TestRoomMemoryAdmission("exact-room");
        assert!(runtime.admit_room_memory(&admission).is_err());

        runtime.memory_factory = Some(
            memory_tools::MemoryToolsFactory::open(&config_dir.join("memory.sqlite")).unwrap(),
        );
        let room = runtime.admit_room_memory(&admission).unwrap();
        let control = PromptControl::yolo(false).with_room_memory(room);
        assert!(matches!(control.memory, PromptMemory::Room(_)));

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn local_memory_uses_resolved_project_or_operator_scope() {
        use ocean_memory::SessionMemoryScope;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let subdir = root.join("src");
        std::fs::create_dir_all(&subdir).unwrap();
        let runtime = runtime(
            temp.path().to_path_buf(),
            provider_config(ProviderId::OpenAi, "test-model", true),
        );
        let workspace_root = root.to_str().unwrap();
        let project = Project {
            id: uuid::Uuid::new_v4(),
            name: "test project".into(),
            workspace_root: workspace_root.into(),
            config: Default::default(),
            created_ms: 0,
            updated_ms: 0,
        };
        assert_eq!(
            runtime.local_memory_scope(workspace_root),
            SessionMemoryScope::Operator
        );
        project::save_all(temp.path(), std::slice::from_ref(&project)).unwrap();
        assert_eq!(
            runtime.local_memory_scope(workspace_root),
            SessionMemoryScope::for_project(project.id)
        );
        assert_eq!(
            runtime.local_memory_scope(temp.path().to_str().unwrap()),
            SessionMemoryScope::Operator
        );
        assert_eq!(
            runtime.local_memory_scope(subdir.to_str().unwrap()),
            SessionMemoryScope::for_project(project.id)
        );
        let nested = Project {
            id: uuid::Uuid::new_v4(),
            workspace_root: subdir.to_str().unwrap().into(),
            ..project.clone()
        };
        let child = subdir.join("child");
        std::fs::create_dir(&child).unwrap();
        project::save_all(temp.path(), &[project, nested.clone()]).unwrap();
        assert_eq!(
            runtime.local_memory_scope(child.to_str().unwrap()),
            SessionMemoryScope::for_project(nested.id)
        );
        std::fs::write(temp.path().join("projects.json"), "{").unwrap();
        assert_eq!(
            runtime.local_memory_scope(workspace_root),
            SessionMemoryScope::Disabled
        );
    }

    #[test]
    fn without_tools_suppresses_combined_room_memory_history_and_resources() {
        struct RefusingResources;
        #[async_trait]
        impl RoomResourceAuthority for RefusingResources {
            async fn resolve(
                &self,
                _scope: &RoomResourceScope,
                _resource_id: &str,
                _op: RoomResourceOp,
            ) -> Result<ResolvedResource, RoomResourceError> {
                panic!("suppressed tools must never resolve a resource")
            }

            async fn record(&self, _scope: &RoomResourceScope, _fact: RoomResourceAuditFact) {
                panic!("suppressed tools must never audit a resource")
            }
        }
        let temp = tempfile::TempDir::new().unwrap();
        let factory =
            memory_tools::MemoryToolsFactory::open(&temp.path().join("memory.sqlite")).unwrap();
        let memory = factory
            .admit_room(&TestRoomMemoryAdmission("exact-room"))
            .unwrap();
        let history = admitted_room_history();
        let resources = AdmittedRoomResources::from_admission(
            &TestRoomHistoryAdmission,
            Arc::new(RefusingResources),
            vec![],
        )
        .unwrap();
        for disable_first in [false, true] {
            let mut control = PromptControl::yolo(false);
            if disable_first {
                control = control.without_tools();
            }
            control = control
                .with_room_memory(memory.clone())
                .with_room_history(history.clone())
                .with_room_resources(resources.clone());
            if !disable_first {
                control = control.without_tools();
            }
            let tools = apply_admitted_room_tools(
                vec![
                    tool("read"),
                    tool("retain"),
                    tool("memory_edit"),
                    tool("room_history"),
                    tool("room_list"),
                ],
                control.authorized_capabilities.as_deref(),
                &control.memory,
                control.room_history.as_ref(),
                control.room_resources.as_ref(),
                control.room_mail.as_ref(),
                control.room_turn_tools.as_ref(),
                control.tools_disabled,
            );
            assert!(
                tools.is_empty(),
                "disabled tools must win in either setter order"
            );
        }
    }

    fn temp_config_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "ocean-agent-{name}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::remove_dir_all(&path);
        path
    }

    async fn registry_with_config(config_dir: &Path) -> BuiltCapabilities {
        let config = Settings::load(config_dir).config;
        build_capability_registry(config_dir, &config, None, &OwnedPlugins::default()).await
    }

    /// A Stop hook that runs `script` through `/bin/sh`. Running a script this
    /// process has just written directly can fail with ETXTBSY on Linux while
    /// another test forks, and a hook that fails to start is ignored.
    fn stop_hook(script: &Path, args: &[&Path]) -> Arc<Settings> {
        let mut settings = Settings::default();
        settings.config.hooks = ocean_hooks::HooksConfig {
            stop: vec![ocean_hooks::HookCommand {
                args: std::iter::once(&script)
                    .chain(args)
                    .map(|path| path.display().to_string())
                    .collect(),
                timeout_secs: 10,
                ..ocean_hooks::HookCommand::new("/bin/sh")
            }],
            ..Default::default()
        };
        Arc::new(settings)
    }

    /// Build a `Some(ttl)` from a day count for the GC tests. The GC takes its
    /// TTL as a parameter now (OCEAN-211), so tests pass it explicitly and never
    /// touch the process-global env — no env races, no EnvVarGuard needed.
    fn ttl_days(days: u64) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_secs(days * 24 * 60 * 60))
    }

    /// Backdate a file's mtime by `days` so the GC sees it as aged.
    fn backdate(path: &Path, days: u64) {
        let when =
            std::time::SystemTime::now() - std::time::Duration::from_secs(days * 24 * 60 * 60);
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(when).unwrap();
    }

    #[test]
    fn session_file_gc_prunes_aged_files_keeps_recent() {
        let config_dir = temp_config_dir("session-gc-prune");
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();

        // Two aged sessions, one fresh — all in real workspace buckets.
        let mut old_a = session::Session::new(&model);
        old_a.bind_workspace(Path::new("."));
        let old_a_path = session::save(&config_dir, &old_a).unwrap();

        let mut old_b = session::Session::new(&model);
        old_b.bind_workspace(Path::new("."));
        let old_b_path = session::save(&config_dir, &old_b).unwrap();

        let mut recent = session::Session::new(&model);
        recent.bind_workspace(Path::new("."));
        let recent_path = session::save(&config_dir, &recent).unwrap();

        // Backdate the two "old" files well past a 30-day TTL.
        backdate(&old_a_path, 100);
        backdate(&old_b_path, 45);

        let pruned = session::session_file_gc(&config_dir, ttl_days(30));

        assert_eq!(pruned, 2, "both aged files pruned");
        assert!(!old_a_path.exists(), "100-day file deleted");
        assert!(!old_b_path.exists(), "45-day file deleted");
        assert!(recent_path.exists(), "fresh file kept");

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn session_file_gc_disabled_prunes_nothing() {
        let config_dir = temp_config_dir("session-gc-disabled");
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();

        let mut ancient = session::Session::new(&model);
        ancient.bind_workspace(Path::new("."));
        let ancient_path = session::save(&config_dir, &ancient).unwrap();
        backdate(&ancient_path, 10_000); // way past any default

        // None = disabled (the `0` days case, resolved at the env edge).
        let pruned = session::session_file_gc(&config_dir, None);

        assert_eq!(pruned, 0, "TTL=None disables pruning");
        assert!(ancient_path.exists(), "nothing deleted when disabled");

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn ttl_from_days_zero_is_disabled() {
        assert_eq!(session::ttl_from_days(0), None, "0 days disables pruning");
    }

    #[test]
    fn ttl_from_days_normal_value() {
        assert_eq!(
            session::ttl_from_days(30),
            Some(std::time::Duration::from_secs(30 * 24 * 60 * 60)),
            "30 days resolves to 30 * 86_400 seconds"
        );
    }

    /// OCEAN-211 bug 1: a huge OCEAN_SESSION_TTL_DAYS overflows `days * 86_400`.
    /// Before the fix that panicked in debug (GC runs in from_env) / wrapped to a
    /// tiny TTL in release (deleting sessions the operator wanted kept). The
    /// conversion must now SATURATE to a never-prune TTL instead of panicking or
    /// wrapping.
    #[test]
    fn ttl_from_days_overflow_saturates_to_never_prune() {
        let ttl = session::ttl_from_days(u64::MAX);
        assert_eq!(
            ttl,
            Some(std::time::Duration::MAX),
            "overflow saturates to Duration::MAX, not a wrapped tiny value"
        );
    }

    /// End-to-end of the overflow path: a never-prune TTL must leave even an
    /// aged file untouched — i.e. the saturated value really does behave as
    /// "never prune", never deleting wanted sessions.
    #[test]
    fn session_file_gc_overflow_ttl_keeps_everything() {
        let config_dir = temp_config_dir("session-gc-overflow");
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();

        let mut aged = session::Session::new(&model);
        aged.bind_workspace(Path::new("."));
        let aged_path = session::save(&config_dir, &aged).unwrap();
        backdate(&aged_path, 10_000); // way past any sane TTL

        // Feed the overflow-resolved TTL (u64::MAX days) into the GC.
        let ttl = session::ttl_from_days(u64::MAX);
        let pruned = session::session_file_gc(&config_dir, ttl);

        assert_eq!(pruned, 0, "never-prune TTL deletes nothing");
        assert!(aged_path.exists(), "aged file survives an overflow TTL");

        let _ = std::fs::remove_dir_all(config_dir);
    }

    // OCEAN-115: an image attached to a turn must reach the FIRST user message
    // as a `Content::Image` block, alongside the prompt text, so the provider
    // encoders (OCEAN-99) serialize vision input. This tests the exact seam that
    // `run_prompt` uses to build that message.
    #[test]
    fn build_user_message_attaches_images_as_content_blocks() {
        let images = vec![
            PromptImage {
                mime_type: "image/png".into(),
                data: "AAAA".into(),
            },
            // A data-URL payload: the prefix must be stripped to the base64 body.
            PromptImage {
                mime_type: "image/jpeg".into(),
                data: "data:image/jpeg;base64,BBBB".into(),
            },
        ];
        let msg = build_user_message("look at this".into(), Some(&images));

        let Message::User { content, .. } = msg else {
            panic!("expected a user message");
        };
        // [Text, Image, Image] — text leads, one Image block per attachment.
        assert_eq!(content.len(), 3, "text + 2 images");
        assert!(matches!(&content[0], Content::Text { text } if text == "look at this"));

        match &content[1] {
            Content::Image { data, mime_type } => {
                assert_eq!(mime_type, "image/png");
                assert_eq!(data, "AAAA");
            }
            other => panic!("expected Content::Image, got {other:?}"),
        }
        match &content[2] {
            Content::Image { data, mime_type } => {
                assert_eq!(mime_type, "image/jpeg");
                // data-URL prefix stripped; only the base64 body remains.
                assert_eq!(data, "BBBB");
            }
            other => panic!("expected Content::Image, got {other:?}"),
        }
    }

    // OCEAN-177: a turn carrying a `Content::Image` block must surface in the
    // display projection. `text_from_content` keeps only Text/Thinking, so the
    // transcript entry's `text` is empty for an image-only block — but `images`
    // must still record the attachment (mime_type only, no base64) so a
    // replaying client sees evidence an image was attached.
    #[test]
    fn transcript_entry_reflects_image_turns() {
        let content = vec![
            Content::Text {
                text: "look at this".into(),
            },
            Content::Image {
                data: "AAAAbase64payload".into(),
                mime_type: "image/png".into(),
            },
        ];
        let message = Message::User {
            content,
            timestamp: 1_700_000_000,
        };

        let entry = session::transcript_entry(&message);

        assert_eq!(entry.role, "user");
        assert_eq!(entry.text, "look at this", "text keeps the prompt text");
        assert_eq!(entry.images.len(), 1, "the image block is recorded");
        assert_eq!(entry.images[0].mime_type, "image/png");
        // The base64 payload must NEVER be inlined into the display projection.
        let serialized = serde_json::to_string(&entry).unwrap();
        assert!(
            !serialized.contains("AAAAbase64payload"),
            "image bytes must not leak into the transcript entry"
        );

        // An image-ONLY block still yields a non-empty projection via `images`
        // even though `text` is empty.
        let image_only = Message::User {
            content: vec![Content::Image {
                data: "BBBB".into(),
                mime_type: "image/jpeg".into(),
            }],
            timestamp: 1_700_000_001,
        };
        let entry = session::transcript_entry(&image_only);
        assert!(entry.text.is_empty(), "no Text/Thinking → empty text");
        assert_eq!(entry.images.len(), 1);
        assert_eq!(entry.images[0].mime_type, "image/jpeg");
    }

    // A turn with no images produces an empty `images` vec, which serde elides
    // from the wire (`skip_serializing_if = "Vec::is_empty"`) — additive and
    // backwards-compatible for existing clients.
    #[test]
    fn transcript_entry_without_images_omits_images_field() {
        let message = Message::user_text("just text");
        let entry = session::transcript_entry(&message);
        assert!(entry.images.is_empty());
        let serialized = serde_json::to_string(&entry).unwrap();
        assert!(
            !serialized.contains("images"),
            "empty images vec must not serialize"
        );
    }

    // No images → plain-text message, identical to the prior behaviour.
    #[test]
    fn build_user_message_without_images_is_text_only() {
        let none = build_user_message("hi".into(), None);
        let Message::User { content, .. } = none else {
            panic!("expected a user message");
        };
        assert_eq!(content.len(), 1);
        assert!(matches!(&content[0], Content::Text { text } if text == "hi"));

        // An empty image slice is also text-only.
        let empty = build_user_message("hi".into(), Some(&[]));
        let Message::User { content, .. } = empty else {
            panic!("expected a user message");
        };
        assert_eq!(content.len(), 1);
    }

    #[test]
    fn cap_session_history_is_noop_under_limit() {
        let msgs: Vec<Message> = (0..10)
            .map(|i| Message::user_text(format!("m{i}")))
            .collect();
        assert_eq!(cap_session_history(msgs).len(), 10);
    }

    /// One assistant tool_call + its big tool_result pair, ~`kb` KB of result.
    fn tool_round(id: &str, kb: usize) -> [Message; 2] {
        let call = Message::Assistant(ocean_protocol::AssistantMessage {
            content: vec![ocean_protocol::Content::ToolCall {
                id: id.into(),
                name: "read".into(),
                arguments: serde_json::json!({}),
                thought_signature: None,
            }],
            api: "test".into(),
            provider: "test".into(),
            model: "test".into(),
            usage: Default::default(),
            stop_reason: ocean_protocol::StopReason::ToolUse,
            error_message: None,
            timestamp: 0,
        });
        let result = Message::ToolResult(ocean_protocol::ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: "read".into(),
            content: vec![ocean_protocol::Content::text("x".repeat(kb * 1024))],
            is_error: false,
            timestamp: 0,
        });
        [call, result]
    }

    fn assistant_with_usage(usage: ocean_protocol::Usage) -> Message {
        Message::Assistant(ocean_protocol::AssistantMessage {
            content: vec![Content::text("round")],
            api: "test".into(),
            provider: "test".into(),
            model: "test".into(),
            usage,
            stop_reason: ocean_protocol::StopReason::ToolUse,
            error_message: None,
            timestamp: 0,
        })
    }

    #[test]
    fn usage_of_completed_rounds_sums_counters_and_measures_the_last_request() {
        let round = |input, output, cache_read, total_tokens| {
            assistant_with_usage(ocean_protocol::Usage {
                input,
                output,
                cache_read,
                total_tokens,
                ..Default::default()
            })
        };
        let messages = vec![
            round(1_000, 300, 50_000, 51_300),
            Message::user_text("a tool result stands between rounds"),
            round(1_200, 250, 52_000, 53_450),
        ];
        let usage = usage_of_completed_rounds(&messages, 200_000);
        assert_eq!(usage.input, 2_200);
        assert_eq!(usage.output, 550);
        assert_eq!(usage.cache_read, 102_000);
        assert_eq!(usage.total_tokens, 104_750);
        assert_eq!(usage.context_tokens, 53_450, "the last measured request");
        assert_eq!(usage.context_window, 200_000);
        assert!(usage.context_is_floor);

        // Nothing completed: no usage and no context claim.
        assert_eq!(
            usage_of_completed_rounds(&[Message::user_text("hi")], 200_000),
            TokenUsage::default()
        );
    }

    #[test]
    fn continuation_usage_adds_counters_and_replaces_the_context_measurement() {
        let mut usage = TokenUsage {
            input: 100,
            output: 20,
            cache_read: 60_000,
            cache_write: 5,
            total_tokens: 60_125,
            context_tokens: 60_000,
            context_window: 200_000,
            context_is_floor: false,
        };
        add_continuation_usage(
            &mut usage,
            &TokenUsage {
                input: 50,
                output: 10,
                cache_read: 95_000,
                cache_write: 0,
                total_tokens: 95_060,
                context_tokens: 95_000,
                context_window: 200_000,
                // A continuation that failed after this round.
                context_is_floor: true,
            },
        );
        assert_eq!(usage.input, 150);
        assert_eq!(usage.output, 30);
        assert_eq!(usage.cache_read, 155_000);
        assert_eq!(usage.total_tokens, 155_185);
        // The stale 60K reading used to survive the continuation.
        assert_eq!(usage.context_tokens, 95_000);
        assert!(
            usage.context_is_floor,
            "the reading's provenance travels with the reading"
        );

        // A continuation with no measurement keeps the earlier reading.
        add_continuation_usage(&mut usage, &TokenUsage::default());
        assert_eq!(usage.context_tokens, 95_000);
        assert_eq!(usage.context_window, 200_000);
    }

    #[test]
    fn mixed_known_and_unknown_completed_rounds_keep_total_unknown() {
        let round = |total_tokens| {
            assistant_with_usage(ocean_protocol::Usage {
                input: 10,
                output: 5,
                total_tokens,
                ..Default::default()
            })
        };
        for messages in [
            vec![round(100), round(0), round(200)],
            vec![round(0), round(100)],
        ] {
            let usage = usage_of_completed_rounds(&messages, 200_000);
            assert_eq!(usage.total_tokens, 0);
            assert_eq!(usage.input, messages.len() as u64 * 10);
            assert_eq!(usage.output, messages.len() as u64 * 5);
        }
    }

    #[test]
    fn unknown_continuation_keeps_aggregate_total_unknown() {
        let known = TokenUsage {
            total_tokens: 100,
            ..Default::default()
        };
        let unknown = TokenUsage::default();

        let mut prior_known = known;
        add_continuation_usage(&mut prior_known, &unknown);
        assert_eq!(prior_known.total_tokens, 0);

        let mut prior_unknown = unknown;
        add_continuation_usage(&mut prior_unknown, &known);
        assert_eq!(prior_unknown.total_tokens, 0);
    }

    /// Replays one scripted provider round per call; the last script repeats.
    struct ScriptedTurnProvider {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        rounds: Vec<Vec<ocean_protocol::AssistantMessageEvent>>,
    }
    #[async_trait]
    impl ocean_protocol::Provider for ScriptedTurnProvider {
        async fn stream(
            &self,
            _model: &ocean_protocol::Model,
            _ctx: &ocean_protocol::Context,
            _options: &ocean_protocol::StreamOptions,
        ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let round = self.rounds[call.min(self.rounds.len() - 1)].clone();
            let events: Vec<ocean_protocol::Result<ocean_protocol::AssistantMessageEvent>> =
                round.into_iter().map(Ok).collect();
            Ok(Box::pin(futures::stream::iter(events)))
        }
    }

    // Store the lifecycle marker as opaque JSON: this fixture requires no
    // schema constructors or startup-recovery API. The repeated unfinished
    // identity is intentional; a refusal must not terminalize someone else's
    // already-admitted turn, even when its request id and prompt match.
    fn refusal_session_fixture(
        rt: &AgentRuntime,
        unfinished: bool,
    ) -> (SessionId, RequestId, std::path::PathBuf, Vec<u8>) {
        let mut prior = session::Session::new(&rt.snapshot().model);
        prior.last_turn_status = Some(if unfinished { "running" } else { "completed" }.into());
        let path = session::save(&rt.config_dir, &prior).unwrap();
        let prior_id = RequestId::new_v4();
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        json["durable_turn"] = serde_json::json!({
            "request_id": prior_id,
            "started_ms": 100,
            "finished_ms": if unfinished { None } else { Some(123) },
            "prompt": "must not be admitted",
            "accepted_user_boundary": null
        });
        let bytes = format!("{}\n", serde_json::to_string_pretty(&json).unwrap()).into_bytes();
        std::fs::write(&path, &bytes).unwrap();
        (
            prior.id,
            if unfinished {
                prior_id
            } else {
                RequestId::new_v4()
            },
            path,
            bytes,
        )
    }

    #[tokio::test]
    async fn native_cli_refusal_preserves_durable_session_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mut failures = Vec::new();
        for provider in ["grok", "cursor", "antigravity"] {
            for (restricted, unfinished) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                // Sandboxed grok is approved per launch instead of refused for
                // a non-skip-all policy; only its restricted contexts refuse here.
                if provider == "grok" && !restricted {
                    continue;
                }
                // Keep readiness hermetic: only the resolved execution model is
                // native; the synthetic provider selection never probes a CLI.
                let rt = runtime_with_env(
                    dir.path().into(),
                    provider_config(ProviderId::Fake, "fake-ok", false),
                    Some(ProviderEnv::default()),
                );
                rt.state.write().unwrap().model.api = "native-cli".into();
                rt.state.write().unwrap().model.provider = provider.into();
                let (session_id, request_id, path, bytes) =
                    refusal_session_fixture(&rt, unfinished);
                let mut control = PromptControl::new(Arc::new(ocean_runtime::AllowAllPolicy));
                control.tools_disabled = restricted;
                let req = serde_json::from_value(serde_json::json!({
                    "prompt": "must not be admitted", "cwd": dir.path(),
                    "session_id": session_id, "request_id": request_id
                }))
                .unwrap();
                let lease = rt.try_session_operation(session_id).unwrap();
                let result = rt.prompt_with_lease(req, control, &lease).await;
                assert!(!result.ok);
                assert!(
                    result.stderr.contains(if restricted {
                        "restricted_context"
                    } else {
                        "skip_all"
                    }),
                    "{}",
                    result.stderr
                );
                assert_eq!(result.code, Some(1));
                assert_eq!(result.stop_reason, "runtime_error");
                let unchanged = std::fs::read(&path).unwrap() == bytes;
                let dispatched = rt.test_dispatch_attempts.lock().unwrap().len();
                if !unchanged || dispatched != 0 {
                    failures.push(format!(
                        "unfinished={unfinished}, refusal={}, unchanged={unchanged}, dispatches={dispatched}",
                        result.stderr
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[tokio::test]
    async fn strict_refusal_preserves_durable_session_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mut failures = Vec::new();
        for case in 0..3 {
            for unfinished in [false, true] {
                let rt = runtime_with_env(
                    dir.path().into(),
                    provider_config(ProviderId::Fake, "fake-ok", false),
                    Some(ProviderEnv::default()),
                );
                let (session_id, request_id, path, bytes) =
                    refusal_session_fixture(&rt, unfinished);
                let mut control = PromptControl::new(Arc::new(ocean_runtime::AllowAllPolicy));
                control.strict_tool_allowlist = Some(if case == 0 {
                    vec![]
                } else {
                    vec!["read".into()]
                });
                if case == 1 {
                    control.agent_capabilities = Some((
                        dir.path().into(),
                        vec![agentdir::SubprocessCapability {
                            name: None,
                            command: "must-not-start".into(),
                            args: vec![],
                            cwd: None,
                            env: Default::default(),
                        }],
                    ));
                }
                let req = serde_json::from_value(serde_json::json!({
                    "prompt": "must not be admitted", "cwd": dir.path(),
                    "session_id": session_id, "request_id": request_id
                }))
                .unwrap();
                let lease = rt.try_session_operation(session_id).unwrap();
                let result = rt.prompt_with_lease(req, control, &lease).await;
                assert!(!result.ok);
                assert!(
                    result.stderr.contains(if case == 1 {
                        "required_named_agent_subprocess_unsupported"
                    } else {
                        "required_named_agent_tools_unavailable"
                    }),
                    "{}",
                    result.stderr
                );
                assert_eq!(result.code, Some(1));
                assert_eq!(result.stop_reason, "runtime_error");
                let unchanged = std::fs::read(&path).unwrap() == bytes;
                let dispatched = rt.test_dispatch_attempts.lock().unwrap().len();
                if !unchanged || dispatched != 0 {
                    failures.push(format!(
                        "unfinished={unfinished}, refusal={}, unchanged={unchanged}, dispatches={dispatched}",
                        result.stderr
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[tokio::test]
    async fn route_refusal_preserves_durable_session_bytes() {
        for invalid_model in [false, true] {
            for unfinished in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let config = if invalid_model {
                    provider_config(ProviderId::Fake, "fake-ok", false)
                } else {
                    provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false)
                };
                let rt = runtime_with_env(dir.path().into(), config, Some(ProviderEnv::default()));
                let (session_id, request_id, path, bytes) =
                    refusal_session_fixture(&rt, unfinished);
                let mut control = PromptControl::yolo(true);
                if invalid_model {
                    control.model_id = Some("not-a-real-ocean-route-715".into());
                }
                let req = serde_json::from_value(serde_json::json!({
                    "prompt": "must not be admitted", "cwd": dir.path(),
                    "session_id": session_id, "request_id": request_id
                }))
                .unwrap();
                let lease = rt.try_session_operation(session_id).unwrap();
                let response = rt.prompt_with_lease(req, control, &lease).await;
                assert!(!response.ok);
                assert_eq!(response.code, Some(if invalid_model { 400 } else { 503 }));
                assert_eq!(
                    response.stop_reason,
                    if invalid_model {
                        "invalid_request"
                    } else {
                        "provider_unavailable"
                    }
                );
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
                assert!(rt.test_dispatch_attempts.lock().unwrap().is_empty());
            }
        }
    }

    #[tokio::test]
    async fn strict_named_agent_without_tools_still_completes_fake_turn() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime_with_env(
            dir.path().into(),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(ProviderEnv::default()),
        );
        let (session_id, request_id, _, _) = refusal_session_fixture(&rt, false);
        let req = serde_json::from_value(serde_json::json!({
            "prompt": "accepted without tools", "cwd": dir.path(),
            "session_id": session_id, "request_id": request_id
        }))
        .unwrap();
        let lease = rt.try_session_operation(session_id).unwrap();
        let result = rt
            .prompt_with_lease(
                req,
                PromptControl::yolo(true)
                    .with_strict_tool_allowlist(vec![])
                    .without_tools(),
                &lease,
            )
            .await;
        assert!(result.ok, "{}", result.stderr);
        assert_eq!(*rt.test_dispatch_attempts.lock().unwrap(), ["fake"]);
        let stored = rt.session_detail(session_id).unwrap();
        assert_eq!(stored.last_turn_status.as_deref(), Some("completed"));
        let marker = stored.durable_turn.as_ref().unwrap();
        assert_eq!(marker.request_id, request_id);
        assert!(marker.finished_ms.is_some());
    }

    #[tokio::test]
    async fn strict_named_agent_fallback_refusal_finishes_only_the_dispatched_identity() {
        let mut rt = provider_refusal_runtime(
            "strict-fallback-terminal",
            provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]),
        );
        rt.test_dispatch_status
            .insert(ProviderId::Google.as_str(), 503);
        let (session_id, request_id, _, _) = refusal_session_fixture(&rt, true);
        let req = serde_json::from_value(serde_json::json!({
            "prompt": "must not be admitted", "cwd": rt.config_dir,
            "session_id": session_id, "request_id": request_id
        }))
        .unwrap();
        let lease = rt.try_session_operation(session_id).unwrap();
        let result = rt
            .prompt_with_lease(
                req,
                PromptControl::yolo(true).with_strict_tool_allowlist(vec!["read".into()]),
                &lease,
            )
            .await;
        assert!(!result.ok);
        assert_eq!(result.code, Some(1));
        assert_eq!(result.stop_reason, "runtime_error");
        assert!(result
            .stderr
            .contains("required_named_agent_tools_unavailable"));
        assert_eq!(
            *rt.test_dispatch_attempts.lock().unwrap(),
            [ProviderId::Google.as_str()]
        );
        let stored = rt.session_detail(session_id).unwrap();
        assert_eq!(stored.last_turn_status.as_deref(), Some("failed"));
        assert_eq!(stored.last_turn_error.as_deref(), Some("runtime_error"));
        let marker = stored.durable_turn.as_ref().unwrap();
        assert_eq!(marker.request_id, request_id);
        assert_eq!(marker.started_ms, 100);
        assert_eq!(marker.prompt, "must not be admitted");
        assert_eq!(marker.accepted_user_boundary, Some(1));
        assert!(marker.finished_ms.is_some());
        assert_eq!(
            stored
                .transcript
                .iter()
                .filter(|entry| entry.role == "user")
                .count(),
            1
        );
        std::fs::remove_dir_all(&rt.config_dir).unwrap();
    }

    #[tokio::test]
    async fn durable_turn_boot_recovery() {
        let config_dir = temp_config_dir("durable-turn-recovery");
        let boot = || {
            runtime_with_env(
                config_dir.clone(),
                provider_config(ProviderId::Fake, "fake-ok", false),
                Some(ProviderEnv::default()),
            )
        };
        let rt = boot();
        let create = || {
            rt.create_session(config_dir.to_str().unwrap(), None)
                .unwrap()
                .0
        };
        let active = create();
        let historical = create();
        let completed = create();
        let request_id = RequestId::new_v4();
        let req = PromptRequest {
            prompt: "exact admitted prompt".into(),
            request_id: Some(request_id),
            session_id: Some(active),
            create_if_missing: false,
            cwd: config_dir.display().to_string(),
            images: None,
            max_turns: None,
            yolo: false,
            project_id: None,
            client_type: None,
            decision_token: None,
        };
        // A markerless historical session must not be inferred to be running.
        let mut old = session::load(&config_dir, historical).unwrap();
        old.last_turn_status = Some("running".into());
        old.replace_messages(vec![Message::user_text("historical")]);
        session::save(&config_dir, &old).unwrap();
        let old = rt.session_detail(historical).unwrap();

        let mut done_req = req.clone();
        done_req.session_id = Some(completed);
        done_req.request_id = None;
        let done_response = rt.prompt(done_req, PromptControl::yolo(false)).await;
        assert!(done_response.ok);
        let done = rt.session_detail(completed).unwrap();
        let done_turn = done.durable_turn.as_ref().unwrap();
        assert_eq!(Some(done_turn.request_id), done_response.request_id);
        assert!(done_turn.finished_ms.is_some());
        assert_eq!(done_turn.accepted_user_boundary, Some(1));

        let lease = rt.try_session_operation(active).unwrap();
        rt.record_turn_started_with_lease(&lease, request_id, &req.prompt)
            .unwrap();
        let admitted = rt.session_detail(active).unwrap().durable_turn.unwrap();
        assert_eq!(admitted.accepted_user_boundary, None);
        // Execute through the fake transcript path, then simulate losing the
        // daemon before terminal publication.
        rt.run_fake_prompt(
            req.clone(),
            PromptControl::yolo(false),
            &rt.snapshot(),
            false,
        )
        .await
        .unwrap();
        let before = rt.session_detail(active).unwrap();
        let marker = before.durable_turn.as_ref().unwrap();
        assert_eq!(marker.started_ms, admitted.started_ms);
        assert_eq!(marker.request_id, request_id);
        assert_eq!(marker.prompt, req.prompt);
        assert_eq!(marker.accepted_user_boundary, Some(1));
        assert_eq!(before.last_turn_status.as_deref(), Some("running"));
        drop(lease);
        drop(rt);

        let rt = boot();
        let recovered = rt.interrupt_unfinished_turns();
        assert!(recovered.is_empty());
        let after = rt.session_detail(active).unwrap();
        assert_eq!(after.id, active);
        assert_eq!(after.transcript, before.transcript);
        assert_eq!(after.messages, before.messages);
        let mut expected = marker.clone();
        expected.finished_ms = after.durable_turn.as_ref().unwrap().finished_ms;
        assert!(expected.finished_ms.is_some());
        assert_eq!(after.durable_turn.as_ref(), Some(&expected));
        assert_eq!(after.last_turn_status.as_deref(), Some("interrupted"));
        assert_eq!(after.last_turn_error.as_deref(), Some("daemon_restarted"));
        assert_eq!(rt.session_detail(historical).unwrap(), old);
        assert_eq!(rt.session_detail(completed).unwrap(), done);
        drop(rt);

        let rt = boot();
        assert!(rt.interrupt_unfinished_turns().is_empty());
        let lease = rt.try_session_operation(active).unwrap();
        assert!(rt
            .record_turn_started_with_lease(&lease, request_id, &req.prompt)
            .is_err());
        let duplicate = rt
            .prompt_with_lease(req.clone(), PromptControl::yolo(false), &lease)
            .await;
        assert!(!duplicate.ok);
        assert_eq!(rt.session_detail(active).unwrap(), after);
        let successor = RequestId::new_v4();
        rt.record_turn_started_with_lease(&lease, successor, "next")
            .unwrap();
        let next = rt.session_detail(active).unwrap();
        let mut stale = done_response;
        stale.session_id = Some(active);
        stale.request_id = Some(request_id);
        rt.record_turn_completed_with_lease(&lease, &stale).unwrap();
        assert_eq!(rt.session_detail(active).unwrap(), next);
        drop(lease);
        std::fs::remove_dir_all(config_dir).unwrap();
    }

    #[test]
    fn the_first_turn_of_a_session_is_continued_as_the_agent_it_ran_as() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime_with_env(
            dir.path().into(),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(ProviderEnv::default()),
        );
        let (session_id, turn_id) = (SessionId::new_v4(), RequestId::new_v4());
        let cwd = dir.path().to_str().unwrap();
        let lease = rt.try_session_operation(session_id).unwrap();
        rt.record_new_provenanced_turn_started_with_lease(
            &lease,
            turn_id,
            "read it",
            cwd,
            Some("test".into()),
            Some("reader".into()),
            true,
            Some("fake/fake-ok".into()),
            None,
        )
        .unwrap();
        drop(lease);
        assert!(rt.interrupt_unfinished_turns().is_empty());
        let owed = PendingContinuation {
            request_id: turn_id,
            cwd: cwd.into(),
            agent: Some("reader".into()),
            agent_strict: true,
            exact_model: Some("fake/fake-ok".into()),
            context: "read it".into(),
            full_request: true,
        };
        assert_eq!(rt.pending_continuations(), [(session_id, owed)]);
    }

    #[cfg(unix)]
    #[test]
    fn durable_turn_boot_recovery_aliases_and_broken_bucket() {
        use std::os::unix::fs::symlink;
        let fixture = tempfile::tempdir().unwrap();
        let config_dir = fixture.path().to_path_buf();
        // Hermetic stand-in for `AgentRuntime::with_config_dir`: that constructor
        // resolves model/credentials from the real process env (and the auth files
        // under the real home). Build with an empty injected env instead, then run
        // the same boot migration the constructor runs before recovery.
        let boot_runtime = || {
            let rt = runtime_with_env(
                config_dir.clone(),
                provider_config(ProviderId::Fake, "fake-ok", false),
                Some(provider_env(&[])),
            );
            rt.migrate_legacy_sessions();
            rt
        };
        let rt = boot_runtime();
        let root = session::sessions_dir(&config_dir);
        let mut fixtures = Vec::new();
        for status in ["running", "completed", "legacy"] {
            let mut stored = session::Session::new_with_route(
                SessionId::new_v4(),
                "fake-ok".into(),
                "fake".into(),
            );
            stored.replace_messages(vec![Message::user_text("preserve transcript")]);
            AgentRuntime::mark_turn_started(
                &mut stored,
                RequestId::new_v4(),
                "prompt",
                None,
                None,
                false,
                None,
                None,
            );
            if status == "completed" {
                stored.last_turn_status = Some(status.into());
                stored.durable_turn.as_mut().unwrap().finished_ms = Some(42);
            } else if status == "legacy" {
                stored.durable_turn = None;
            }
            let path = session::save(&config_dir, &stored).unwrap();
            fixtures.push((stored, path.clone(), std::fs::read(path).unwrap()));
        }
        // Neither a misnamed running backup nor a FIFO is authoritative.
        let mut backup = fixtures[0].0.clone();
        backup.id = fixtures[1].0.id;
        backup.updated_ms += 1000;
        std::fs::write(
            root.join("legacy/backup.json"),
            serde_json::to_vec(&backup).unwrap(),
        )
        .unwrap();
        let fifo = root.join("legacy/pipe.json");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        symlink(&fifo, root.join("legacy/pipe-link.json")).unwrap();
        // Aliases on both sides of the real bucket in lexical order.
        for name in ["a-alias", "z-alias"] {
            symlink(root.join("legacy"), root.join(name)).unwrap();
        }
        symlink(config_dir.join("missing"), root.join("dangling")).unwrap();
        std::fs::write(root.join("not-a-bucket"), b"ignored").unwrap();
        assert!(rt.interrupt_unfinished_turns().is_empty());
        for (stored, path, bytes) in &fixtures {
            let after = session::load(&config_dir, stored.id).unwrap();
            assert_eq!(
                session::session_detail(after.clone()).messages,
                session::session_detail(stored.clone()).messages
            );
            if stored.last_turn_status.as_deref() == Some("completed")
                || stored.durable_turn.is_none()
            {
                assert_eq!(std::fs::read(path).unwrap(), *bytes);
            } else {
                assert_eq!(after.last_turn_status.as_deref(), Some("interrupted"));
            }
        }
        // A newer settled copy wins over an unfinished stale copy, and is not queued.
        let (stored, path, original) = &fixtures[0];
        let mut done = stored.clone();
        done.updated_ms += 1;
        done.last_turn_status = Some("completed".into());
        done.durable_turn.as_mut().unwrap().finished_ms = Some(42);
        done.messages.push(Message::user_text("newer settled"));
        let bytes = serde_json::to_vec(&done).unwrap();
        let name = path.file_name().unwrap();
        for (stale, latest) in [
            (path.clone(), root.join("settled").join(name)),
            (root.join(name), path.clone()),
            (path.clone(), root.join(name)),
        ] {
            std::fs::create_dir_all(latest.parent().unwrap()).unwrap();
            std::fs::write(&stale, original).unwrap();
            std::fs::write(&latest, &bytes).unwrap();
            // Seed conflicts BEFORE the production constructor runs migration.
            let boot = boot_runtime();
            assert!(boot.interrupt_unfinished_turns().is_empty());
            assert_eq!(std::fs::read(&latest).unwrap(), bytes);
            assert_eq!(std::fs::read(&stale).unwrap(), *original);
            std::fs::remove_file(latest).unwrap();
            std::fs::remove_file(stale).unwrap();
        }
        std::fs::write(path, original).unwrap();
        // Recovery also follows a bucket whose only real path is outside the store.
        let external = config_dir.join("external");
        std::fs::rename(root.join("legacy"), &external).unwrap();
        symlink(&external, root.join("legacy")).unwrap();
        // ENOTDIR is an error, not a dangling link. Normal resume stays fail-closed.
        let file = config_dir.join("file");
        std::fs::write(&file, b"not a directory").unwrap();
        let broken = root.join("broken");
        symlink(file.join("child"), &broken).unwrap();
        assert!(session::load_resumable(&config_dir, stored.id).is_err());
        assert_eq!(rt.interrupt_unfinished_turns().len(), 1);
        let after: session::Session =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(after.last_turn_status.as_deref(), Some("interrupted"));
        std::fs::remove_file(broken).unwrap();
        assert!(rt.interrupt_unfinished_turns().is_empty());
    }

    /// Child half of [`production_constructor_migrates_before_recovery`]. It
    /// does nothing unless the parent spawned it with a scrubbed env, because
    /// the production constructor reads the process env and home.
    #[test]
    fn production_constructor_migrates_before_recovery_child() {
        let Some(config_dir) = std::env::var_os("OCEAN_AGENT_CONSTRUCTOR_PROBE_DIR") else {
            return;
        };
        let config_dir = PathBuf::from(config_dir);
        let mut stored =
            session::Session::new_with_route(SessionId::new_v4(), "fake-ok".into(), "fake".into());
        AgentRuntime::mark_turn_started(
            &mut stored,
            RequestId::new_v4(),
            "prompt",
            None,
            None,
            false,
            None,
            None,
        );
        // A loose pre-bucket file: recovery only sees it once migration moves it.
        let root = session::sessions_dir(&config_dir);
        std::fs::create_dir_all(&root).unwrap();
        let loose = root.join(format!("{}.json", stored.id));
        std::fs::write(&loose, serde_json::to_vec(&stored).unwrap()).unwrap();
        let rt = AgentRuntime::with_config_dir(config_dir.clone()).unwrap();
        assert!(!loose.exists(), "the constructor migrates loose sessions");
        assert!(rt.interrupt_unfinished_turns().is_empty());
        let after = session::load(&config_dir, stored.id).unwrap();
        assert_eq!(after.last_turn_status.as_deref(), Some("interrupted"));
    }

    /// Run one test in a child process with a cleared env and a temp HOME, so
    /// that a constructor in it never reads real credentials or the real home.
    #[cfg(unix)]
    fn run_constructor_probe(test: &str, folder: &Path, settings: &[(&str, &std::ffi::OsStr)]) {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--test-threads=1"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", folder.join("home"))
            .env("TMPDIR", folder)
            .env("OCEAN_MODEL", "fake-ok")
            .envs(settings.iter().copied())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "child failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// The production constructor runs legacy migration before boot recovery.
    #[cfg(unix)]
    #[test]
    fn production_constructor_migrates_before_recovery() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home");
        let config_dir = fixture.path().join("config");
        std::fs::create_dir_all(&home).unwrap();
        run_constructor_probe(
            "tests::production_constructor_migrates_before_recovery_child",
            fixture.path(),
            &[("OCEAN_AGENT_CONSTRUCTOR_PROBE_DIR", config_dir.as_os_str())],
        );
        assert_eq!(
            std::fs::read_dir(&home).unwrap().count(),
            0,
            "temp HOME untouched"
        );
    }

    #[test]
    fn durable_turn_boot_recovery_serde_compatibility() {
        let config_dir = temp_config_dir("durable-turn-serde");
        let rt = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        let id = rt
            .create_session(config_dir.to_str().unwrap(), None)
            .unwrap()
            .0;
        let legacy = serde_json::to_value(rt.session_detail(id).unwrap()).unwrap();
        assert!(legacy.get("durable_turn").is_none());
        assert!(serde_json::from_value::<SessionDetail>(legacy)
            .unwrap()
            .durable_turn
            .is_none());
        let lease = rt.try_session_operation(id).unwrap();
        rt.record_turn_started_with_lease(&lease, RequestId::new_v4(), "test")
            .unwrap();
        let detail = rt.session_detail(id).unwrap();
        let encoded = serde_json::to_value(&detail).unwrap();
        assert_eq!(
            serde_json::from_value::<SessionDetail>(encoded).unwrap(),
            detail
        );
        std::fs::remove_dir_all(config_dir).unwrap();
    }

    #[tokio::test]
    async fn turn_limit_reports_the_outcome_and_persists_the_reply() {
        use ocean_protocol::{AssistantMessageEvent, StopReason};

        let config_dir = temp_config_dir("turn-limit-outcome");
        let mut runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
        );
        let mut tool_round = scripted_assistant("");
        tool_round.content = vec![Content::ToolCall {
            id: "call-1".into(),
            name: "ls".into(),
            arguments: serde_json::json!({ "path": "." }),
            thought_signature: None,
        }];
        tool_round.stop_reason = ocean_protocol::StopReason::ToolUse;
        tool_round.usage = ocean_protocol::Usage {
            input: 39_000,
            output: 1_000,
            total_tokens: 40_000,
            ..Default::default()
        };
        let tool = vec![AssistantMessageEvent::Done {
            reason: StopReason::ToolUse,
            message: tool_round,
        }];
        let reply = |text| {
            vec![AssistantMessageEvent::Done {
                reason: StopReason::Stop,
                message: scripted_assistant(text),
            }]
        };
        let note = "I reached the step limit for this turn.";
        let cases = [
            (vec![tool.clone()], "max_turns", note, true),
            (vec![tool.clone(), reply("")], "max_turns", note, false),
            (
                vec![tool.clone(), reply("Summary.")],
                "max_turns",
                note,
                false,
            ),
            (vec![reply("Done.")], "completed", "Done.", false),
            (
                [vec![tool; 6], vec![reply("Stuck on this step.")]].concat(),
                "repeat",
                "Stuck on this step.",
                false,
            ),
        ];

        for (rounds, status, expected_text, context_is_floor) in cases {
            let model_rounds = rounds.len();
            // A repeat stop is only a repeat stop with rounds left to spend.
            let max_turns = model_rounds + if status == "repeat" { 5 } else { 0 };
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            runtime.test_turn_provider =
                Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
                    calls: calls.clone(),
                    rounds,
                })));
            let session_id = SessionId::new_v4();
            let lease = runtime.try_session_operation(session_id).unwrap();
            let res = runtime
                .prompt_with_lease(
                    PromptRequest {
                        prompt: "list the directory".into(),
                        images: None,
                        request_id: None,
                        session_id: Some(session_id),
                        create_if_missing: true,
                        max_turns: Some(max_turns as u32),
                        yolo: true,
                        cwd: config_dir.display().to_string(),
                        project_id: None,
                        client_type: None,
                        decision_token: None,
                    },
                    PromptControl::yolo(true),
                    &lease,
                )
                .await;

            assert!(res.ok, "{}", res.stderr);
            assert_eq!(res.stop_reason, status);
            assert_eq!(res.model_rounds, model_rounds as u32);
            assert!(res.stdout.contains(expected_text), "{}", res.stdout);
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::SeqCst),
                model_rounds
            );
            assert_eq!(res.usage.context_is_floor, context_is_floor);
            if context_is_floor {
                assert_eq!(res.usage.context_tokens, 40_000);
            }
            let detail = runtime.session_detail(session_id).unwrap();
            assert_eq!(detail.last_turn_status.as_deref(), Some(status));
            assert_eq!(detail.last_turn_error, None);
            assert_eq!(detail.model_rounds, model_rounds as u32);
            assert_eq!(detail.last_turn_model_rounds, Some(model_rounds as u32));
            let turn = detail.durable_turn.as_ref().unwrap();
            assert_eq!(Some(turn.request_id), res.request_id);
            assert_eq!(turn.accepted_user_boundary, Some(1));
            assert!(turn.finished_ms.is_some());
            let last = detail.transcript.last().unwrap();
            assert_eq!(last.role, "assistant");
            assert!(last.text.contains(expected_text), "{}", last.text);
        }
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn lean_tool_route_is_local_or_small() {
        for (provider, base_url, context_window, lean) in [
            (ProviderId::Ollama, "http://127.0.0.1:1", 200_000, true),
            (ProviderId::LlamaCpp, "http://127.0.0.1:1", 200_000, true),
            (ProviderId::Mesh, "http://127.0.0.1:1", 200_000, true),
            (
                ProviderId::OpenAi,
                "https://api.openai.com/v1",
                32_000,
                true,
            ),
            (
                ProviderId::OpenAi,
                "https://api.openai.com/v1",
                200_000,
                false,
            ),
        ] {
            let selection = ocean_providers::ModelSelection {
                provider: provider.clone(),
                model: "fixture".into(),
                base_url: base_url.into(),
                context_window,
                max_output_tokens: 1_024,
            };
            assert_eq!(
                lean_tool_route(&selection, context_window),
                lean,
                "{provider:?} {context_window}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_hook_continuations_share_max_turns_budget() {
        use ocean_protocol::{AssistantMessageEvent, StopReason};

        let config_dir = temp_config_dir("stop-hook-max-turns-budget");
        std::fs::create_dir_all(&config_dir).unwrap();
        let hook_path = config_dir.join("always-block-stop.sh");
        let hook_log = config_dir.join("hook-hits.log");
        std::fs::write(
            &hook_path,
            "#!/bin/sh\ncat >/dev/null\nprintf 'hit\\n' >> \"$1\"\nprintf '{\"decision\":\"block\",\"reason\":\"keep going\"}\\n'\n",
        )
        .unwrap();
        let mut tool_round = scripted_assistant("");
        tool_round.content = vec![Content::ToolCall {
            id: "call-hook".into(),
            name: "ls".into(),
            arguments: serde_json::json!({ "path": "." }),
            thought_signature: None,
        }];
        tool_round.stop_reason = StopReason::ToolUse;
        let tool_ev = || {
            vec![AssistantMessageEvent::Done {
                reason: StopReason::ToolUse,
                message: tool_round.clone(),
            }]
        };
        let text_ev = |text: &str| {
            vec![AssistantMessageEvent::Done {
                reason: StopReason::Stop,
                message: scripted_assistant(text),
            }]
        };

        let cases = [
            // Initial run exhausts max_turns=3 (2 tool rounds + 1 synthesis):
            // Stop hook still runs, but cannot grant a fresh budget or overwrite max_turns.
            (
                3u32,
                3usize,
                1usize,
                vec![
                    tool_ev(),
                    tool_ev(),
                    text_ev("initial summary"),
                    text_ev("extra"),
                ],
            ),
            // Initial run uses 1 round; continuation gets remaining 2 rounds +
            // at most 1 extra synthesis round = 4 rounds total; Stop hook fires
            // after both the initial run and the capped continuation.
            (
                3u32,
                4usize,
                2usize,
                vec![
                    text_ev("initial done"),
                    tool_ev(),
                    tool_ev(),
                    text_ev("continuation summary"),
                    text_ev("must not run"),
                ],
            ),
            // Initial run uses its entire max_turns=1 budget cleanly; a
            // blocking Stop hook runs, has 0 rounds left, and stops with max_turns.
            (
                1u32,
                1usize,
                1usize,
                vec![text_ev("single round"), text_ev("extra")],
            ),
        ];

        for (max_turns, expected_rounds, expected_hook_hits, rounds) in cases {
            let _ = std::fs::remove_file(&hook_log);
            let mut runtime = runtime(
                config_dir.clone(),
                provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
            );
            runtime.settings = stop_hook(&hook_path, &[&hook_log]);
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            runtime.test_turn_provider =
                Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
                    calls: calls.clone(),
                    rounds,
                })));
            let session_id = SessionId::new_v4();
            let lease = runtime.try_session_operation(session_id).unwrap();
            let res = runtime
                .prompt_with_lease(
                    PromptRequest {
                        prompt: "run with hook".into(),
                        images: None,
                        request_id: None,
                        session_id: Some(session_id),
                        create_if_missing: true,
                        max_turns: Some(max_turns),
                        yolo: true,
                        cwd: config_dir.display().to_string(),
                        project_id: None,
                        client_type: None,
                        decision_token: None,
                    },
                    PromptControl::yolo(true),
                    &lease,
                )
                .await;

            assert!(res.ok, "{}", res.stderr);
            assert_eq!(res.stop_reason, "max_turns");
            assert_eq!(res.model_rounds, expected_rounds as u32);
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::SeqCst),
                expected_rounds
            );
            assert_eq!(
                std::fs::read_to_string(&hook_log).unwrap().lines().count(),
                expected_hook_hits
            );
            let detail = runtime.session_detail(session_id).unwrap();
            assert_eq!(detail.last_turn_status.as_deref(), Some("max_turns"));
            assert_eq!(detail.model_rounds, expected_rounds as u32);
            assert_eq!(detail.last_turn_model_rounds, Some(expected_rounds as u32));
        }
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn native_provider_round_timeout_overrides_default() {
        let mut configured = HashMap::new();
        configured.insert(
            "antigravity".into(),
            std::num::NonZeroU32::new(2400).unwrap(),
        );
        let model =
            model_from_provider_config(&provider_config(ProviderId::Antigravity, "auto", false))
                .unwrap();
        let resolved = provider_round_timeout_secs(&configured, "antigravity", "auto");
        assert_eq!(
            AgentConfig::new(model, "test")
                .with_turn_timeout_secs(resolved)
                .turn_timeout_secs(),
            2400
        );
        configured.insert(
            "antigravity/auto".into(),
            std::num::NonZeroU32::new(3600).unwrap(),
        );
        assert_eq!(
            provider_round_timeout_secs(&configured, "antigravity", "auto"),
            Some(3600)
        );
    }

    #[test]
    fn provider_retry_override_is_scoped_to_matching_provider() {
        let retry = settings::parse(
            b"[provider_retry]\nglm = { max_attempts = 8 }\n\"glm/glm-5.4\" = { base_backoff_ms = 2000 }",
        )
        .unwrap()
        .config
        .provider_retry;
        let fallback = ocean_protocol::retry::RetryConfig::default();

        let glm = provider_retry_config(&retry, "glm", "glm-5.4", &fallback);
        let anthropic = provider_retry_config(&retry, "anthropic", "claude-sonnet-4", &fallback);

        assert_eq!(glm.max_attempts, 8);
        assert_eq!(glm.base_delay, std::time::Duration::from_millis(2000));
        assert_eq!(anthropic.max_attempts, 3);
        assert_eq!(anthropic.base_delay, fallback.base_delay);
    }

    #[tokio::test]
    async fn native_usage_snapshots_survive_failed_turn_without_transcript_rows() {
        let config_dir = temp_config_dir("native-usage");
        let mut runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
        );
        let mut failure = scripted_assistant("");
        failure.stop_reason = ocean_protocol::StopReason::Error;
        let progress = |input| ocean_protocol::AssistantMessageEvent::NativeProgress {
            usage: ocean_protocol::Usage {
                input,
                output: 3,
                total_tokens: input + 3,
                ..Default::default()
            },
        };
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            rounds: vec![vec![
                ocean_protocol::AssistantMessageEvent::NativeToolStart {
                    id: "native-cli".into(),
                    name: "delegation".into(),
                    arguments: serde_json::json!({}),
                },
                progress(6),
                progress(12),
                ocean_protocol::AssistantMessageEvent::Error {
                    reason: ocean_protocol::StopReason::Error,
                    error: failure,
                },
            ]],
        })));
        let session_id = SessionId::new_v4();
        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: "work".into(),
                    images: None,
                    request_id: None,
                    session_id: Some(session_id),
                    create_if_missing: true,
                    max_turns: None,
                    yolo: true,
                    cwd: config_dir.display().to_string(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(true),
            )
            .await;
        assert!(!res.ok);
        assert_eq!(
            (res.usage.input, res.usage.output, res.usage.total_tokens),
            (12, 3, 15)
        );
        assert!(res.usage.context_is_floor);
        let detail = runtime.session_detail(session_id).unwrap();
        assert!(detail
            .transcript
            .iter()
            .all(|entry| entry.role != "assistant"));
        let _ = std::fs::remove_dir_all(config_dir);
    }

    /// A turn that completes a tool round and then fails was billed for that
    /// round and its checkpoint is saved. It used to report zero tokens and no
    /// context reading at every layer.
    #[tokio::test]
    async fn failed_turn_reports_usage_for_the_rounds_that_completed() {
        let config_dir = temp_config_dir("failed-turn-usage");
        // `fake-tool` is the keyless model that drives the real agent loop;
        // `fake-ok` short-circuits before it.
        let mut runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
        );
        let tool_round = ocean_protocol::AssistantMessage {
            content: vec![
                Content::text("partial progress"),
                Content::ToolCall {
                    id: "call-1".into(),
                    name: "ls".into(),
                    arguments: serde_json::json!({ "path": "." }),
                    thought_signature: None,
                },
            ],
            api: "test".into(),
            provider: "test".into(),
            model: "scripted".into(),
            usage: ocean_protocol::Usage {
                input: 1_000,
                output: 300,
                cache_read: 50_000,
                cache_write: 2_000,
                total_tokens: 53_300,
                ..Default::default()
            },
            stop_reason: ocean_protocol::StopReason::ToolUse,
            error_message: None,
            timestamp: 0,
        };
        let mut failure = scripted_assistant("");
        failure.content.clear();
        failure.stop_reason = ocean_protocol::StopReason::Error;
        failure.error_message = Some("overloaded_error: scripted outage".into());
        // The failed round reports usage too. It was not completed, so none of
        // it may appear in the turn's figures.
        failure.usage = ocean_protocol::Usage {
            input: 7_777,
            output: 99,
            total_tokens: 7_876,
            ..Default::default()
        };
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
            calls: calls.clone(),
            rounds: vec![
                vec![ocean_protocol::AssistantMessageEvent::Done {
                    reason: ocean_protocol::StopReason::ToolUse,
                    message: tool_round,
                }],
                vec![ocean_protocol::AssistantMessageEvent::Error {
                    reason: ocean_protocol::StopReason::Error,
                    error: failure,
                }],
            ],
        })));

        // A failed turn echoes the caller's session id, so name the session.
        let session_id = SessionId::new_v4();
        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: "list the directory".into(),
                    images: None,
                    request_id: None,
                    session_id: Some(session_id),
                    create_if_missing: true,
                    max_turns: None,
                    yolo: true,
                    cwd: config_dir.display().to_string(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(true),
            )
            .await;

        assert!(!res.ok, "the second round fails the turn");
        assert!(res.stdout.contains("partial progress"), "{}", res.stdout);
        assert!(res.code.is_some());
        assert_eq!(res.stop_reason, "provider_error");
        assert!(res.stderr.contains("scripted outage"), "{}", res.stderr);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(res.usage.input, 1_000);
        assert_eq!(res.usage.output, 300);
        assert_eq!(res.usage.cache_read, 50_000);
        assert_eq!(res.usage.cache_write, 2_000);
        assert_eq!(res.usage.total_tokens, 53_300);
        assert_eq!(res.usage.context_tokens, 53_300);
        assert_eq!(
            res.usage.context_window,
            u64::from(runtime.snapshot().model.context_window)
        );
        assert!(
            res.usage.context_is_floor,
            "the tool result saved after that request is not in the reading"
        );

        // The reported round is the one that was checkpointed.
        let session = session::load_resumable(&config_dir, session_id)
            .unwrap()
            .expect("session persisted");
        assert_eq!(
            session
                .messages
                .iter()
                .filter(|message| matches!(message, Message::ToolResult(_)))
                .count(),
            1
        );
        let _ = std::fs::remove_dir_all(config_dir);
    }

    /// A stop-hook continuation that completes rounds and then fails was billed
    /// for those rounds. The turn it extends succeeded, so the response is ok,
    /// but its usage used to stop at the main turn and keep that turn's
    /// context reading.
    #[tokio::test]
    async fn failed_stop_hook_continuation_still_reports_the_rounds_it_completed() {
        let config_dir = temp_config_dir("stop-hook-continuation-failure");
        std::fs::create_dir_all(&config_dir).unwrap();
        let hook_path = config_dir.join("stop-hook-test.sh");
        std::fs::write(
            &hook_path,
            "#!/bin/sh\ninput=$(cat)\ncase \"$input\" in\n  *'\"stop_hook_active\":true'*) exit 0 ;;\nesac\nprintf '{\"decision\":\"block\",\"reason\":\"hook continuation ping\"}\\n'\n",
        )
        .unwrap();
        let mut runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
        );
        runtime.settings = stop_hook(&hook_path, &[]);

        let round = |content: Vec<Content>, stop_reason, total_tokens: u64| {
            ocean_protocol::AssistantMessage {
                content,
                api: "test".into(),
                provider: "test".into(),
                model: "scripted".into(),
                usage: ocean_protocol::Usage {
                    input: 1_000,
                    output: 100,
                    total_tokens,
                    ..Default::default()
                },
                stop_reason,
                error_message: None,
                timestamp: 0,
            }
        };
        let mut failure = scripted_assistant("");
        failure.content.clear();
        failure.stop_reason = ocean_protocol::StopReason::Error;
        failure.error_message = Some("overloaded_error: scripted outage".into());
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            rounds: vec![
                // The operator's turn: one round, done.
                vec![ocean_protocol::AssistantMessageEvent::Done {
                    reason: ocean_protocol::StopReason::Stop,
                    message: round(
                        vec![Content::text("done")],
                        ocean_protocol::StopReason::Stop,
                        60_000,
                    ),
                }],
                // The continuation: a tool round completes, then the provider fails.
                vec![ocean_protocol::AssistantMessageEvent::Done {
                    reason: ocean_protocol::StopReason::ToolUse,
                    message: round(
                        vec![Content::ToolCall {
                            id: "call-1".into(),
                            name: "ls".into(),
                            arguments: serde_json::json!({ "path": "." }),
                            thought_signature: None,
                        }],
                        ocean_protocol::StopReason::ToolUse,
                        95_000,
                    ),
                }],
                vec![ocean_protocol::AssistantMessageEvent::Error {
                    reason: ocean_protocol::StopReason::Error,
                    error: failure,
                }],
            ],
        })));

        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: "hello".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: true,
                    cwd: config_dir.display().to_string(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(true),
            )
            .await;

        assert!(res.ok, "the operator's turn succeeded: {}", res.stderr);
        assert!(
            res.stderr.contains("stop-hook continuation failed"),
            "{}",
            res.stderr
        );
        assert_eq!(res.usage.input, 2_000, "both completed rounds are counted");
        assert_eq!(res.usage.output, 200);
        assert_eq!(res.usage.total_tokens, 155_000);
        assert_eq!(
            res.usage.context_tokens, 95_000,
            "the continuation's round is the latest measured request"
        );
        // The response is ok, but this reading is from a continuation that
        // failed after it, so it must not be presented as a final round.
        assert!(res.usage.context_is_floor);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    /// A turn that fails before any round completes still reports nothing.
    #[tokio::test]
    async fn turn_that_fails_before_any_round_reports_no_usage() {
        let config_dir = temp_config_dir("failed-turn-no-usage");
        // `fake-tool` is the keyless model that drives the real agent loop;
        // `fake-ok` short-circuits before it.
        let mut runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
        );
        let mut failure = scripted_assistant("");
        failure.content.clear();
        failure.stop_reason = ocean_protocol::StopReason::Error;
        failure.error_message = Some("invalid_request_error: scripted".into());
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            rounds: vec![vec![ocean_protocol::AssistantMessageEvent::Error {
                reason: ocean_protocol::StopReason::Error,
                error: failure,
            }]],
        })));

        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: "hello".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: true,
                    cwd: config_dir.display().to_string(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(true),
            )
            .await;

        assert!(!res.ok);
        assert_eq!(res.usage, TokenUsage::default());
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn compact_history_is_noop_under_trigger() {
        let mut msgs: Vec<Message> = tool_round("a", 4).into_iter().collect();
        // 4KB ≈ 1K tokens against a 200K window — far under the 50% trigger.
        assert_eq!(compact_history(&mut msgs, 200_000), 0);
        let Message::ToolResult(tr) = &msgs[1] else {
            panic!()
        };
        assert!(tr.content[0].as_text().unwrap().len() > 4000, "untouched");
    }

    /// Over the trigger: OLD tool results are elided to the marker, results in
    /// the protected recent window keep their bodies, and pairing is intact.
    /// A second pass elides nothing (byte-stable prefix = warm prompt cache).
    #[test]
    fn compact_history_elides_old_tool_results_and_is_idempotent() {
        // Window 40K tokens → trigger 20K, protect 8K. Ten 20KB (≈5K-token)
        // rounds ≈ 50K tokens total → well over trigger; protect covers ~the
        // newest 1-2 rounds.
        let mut msgs: Vec<Message> = (0..10)
            .flat_map(|i| tool_round(&format!("c{i}"), 20))
            .collect();
        let elided = compact_history(&mut msgs, 40_000);
        assert!(elided >= 5, "old results must be elided, got {elided}");

        // Newest result keeps its body (inside the protected window).
        let Message::ToolResult(newest) = &msgs[19] else {
            panic!()
        };
        assert!(
            newest.content[0].as_text().unwrap().len() > 10_000,
            "the newest tool result must stay verbatim"
        );
        // Oldest result is the marker.
        let Message::ToolResult(oldest) = &msgs[1] else {
            panic!()
        };
        assert_eq!(oldest.content[0].as_text(), Some(COMPACTION_MARKER));
        // Pairing intact: every tool_call id still has a result message.
        for i in (0..20).step_by(2) {
            assert!(matches!(&msgs[i], Message::Assistant(_)));
            assert!(matches!(&msgs[i + 1], Message::ToolResult(_)));
        }

        // Idempotent while nothing new ages out: an immediate second pass
        // rewrites zero messages, so the prefix stays byte-identical.
        let again = compact_history(&mut msgs, 40_000);
        assert_eq!(again, 0, "second pass must not churn bytes");
    }

    /// A user turn carrying `base64` as a screenshot, shaped as the prompt builder sends it.
    fn screenshot_user(base64: String) -> Message {
        Message::User {
            content: vec![
                Content::text("look at this"),
                Content::Image {
                    data: base64,
                    mime_type: "image/png".into(),
                },
            ],
            timestamp: 0,
        }
    }

    /// A 100 KB screenshot costs about 1,600 tokens, not its ~25,600-token base64
    /// length. Counted fairly, these tool rounds plus the picture fit under the
    /// trigger, so the older tool results must stay verbatim.
    #[test]
    fn compact_history_counts_image_at_real_cost_and_keeps_old_results() {
        // Window 40K -> trigger 20K, protect 8K. Fair total ~ 3 x 2K + 1.6K.
        let mut msgs: Vec<Message> = (0..3)
            .flat_map(|i| tool_round(&format!("c{i}"), 8))
            .collect();
        msgs.push(screenshot_user("x".repeat(100 * 1024)));
        let elided = compact_history(&mut msgs, 40_000);
        assert_eq!(elided, 0, "a fairly counted picture must not force elision");
        let Message::ToolResult(oldest) = &msgs[1] else {
            panic!()
        };
        assert_ne!(oldest.content[0].as_text(), Some(COMPACTION_MARKER));
    }

    /// A chat that is really too long is still shortened when it also holds a picture.
    #[test]
    fn compact_history_still_shortens_a_really_long_chat_with_an_image() {
        // Window 40K -> trigger 20K. Ten 20 KB rounds are ~50K tokens on their own.
        let mut msgs: Vec<Message> = (0..10)
            .flat_map(|i| tool_round(&format!("c{i}"), 20))
            .collect();
        msgs.push(screenshot_user("x".repeat(100 * 1024)));
        let elided = compact_history(&mut msgs, 40_000);
        assert!(elided >= 5, "old results must be elided, got {elided}");
        let Message::ToolResult(oldest) = &msgs[1] else {
            panic!()
        };
        assert_eq!(oldest.content[0].as_text(), Some(COMPACTION_MARKER));
    }

    // --- operator compaction: compact_protected_split ------------------------

    fn big_user(chars: usize) -> Message {
        Message::user_text("x".repeat(chars))
    }

    /// Window bounds: empty and short transcripts are fully protected (split
    /// 0); a lone oversized message is still protected (always-keep-last); the
    /// token bound tightens the window; the 20-message count cap binds when
    /// tokens are plentiful.
    #[test]
    fn compact_protected_split_bounds_by_count_tokens_and_keeps_last() {
        // Empty and small-session transcripts: nothing to elide.
        assert_eq!(compact_protected_split(&[], 1_000), 0);
        let small: Vec<Message> = (0..3).map(|_| big_user(10)).collect();
        assert_eq!(compact_protected_split(&small, 1_000), 0);

        // A single message larger than the whole budget is still protected.
        let huge = vec![big_user(10_000)];
        assert_eq!(compact_protected_split(&huge, 1_000), 0);

        // Token bound: 6 × 600-char messages against a 1K window (200-token
        // protect budget) protects only a newest suffix; the split is > 0 and
        // the protected side stays within the budget plus the always-kept last.
        let long: Vec<Message> = (0..6).map(|_| big_user(600)).collect();
        let split = compact_protected_split(&long, 1_000);
        assert!(split > 0, "a long transcript must have an elidable prefix");
        assert!(split < long.len(), "the newest message must stay protected");

        // Count cap: with an enormous token budget the 20-message cap binds.
        let many: Vec<Message> = (0..30).map(|_| big_user(10)).collect();
        assert_eq!(
            compact_protected_split(&many, 1_000_000),
            10,
            "20-message cap must bound the protected window"
        );
    }

    /// The protected window must never BEGIN on a tool result whose
    /// originating assistant call was elided — that orphan pair split is
    /// provider-invalid. Leading orphans are pushed into the summarized side.
    #[test]
    fn compact_protected_split_never_starts_on_an_orphan_tool_result() {
        // Big user + BIG assistant tool-call + result + small tail. The token
        // walk breaks inside the pair so the naive boundary lands on the
        // ToolResult; the split must advance past it.
        let call = Message::Assistant(ocean_protocol::AssistantMessage {
            content: vec![ocean_protocol::Content::ToolCall {
                id: "c1".into(),
                name: "read".into(),
                arguments: serde_json::json!({ "pad": "y".repeat(600) }),
                thought_signature: None,
            }],
            api: "test".into(),
            provider: "test".into(),
            model: "test".into(),
            usage: Default::default(),
            stop_reason: ocean_protocol::StopReason::ToolUse,
            error_message: None,
            timestamp: 0,
        });
        let result = Message::ToolResult(ocean_protocol::ToolResultMessage {
            tool_call_id: "c1".into(),
            tool_name: "read".into(),
            content: vec![ocean_protocol::Content::text("z".repeat(300))],
            is_error: false,
            timestamp: 0,
        });
        let msgs = vec![big_user(600), call, result, Message::user_text("tail")];

        let split = compact_protected_split(&msgs, 1_000);
        assert!(
            !matches!(msgs[split], Message::ToolResult(_)),
            "protected window must not begin on an orphan tool result (split {split})"
        );
        assert_eq!(split, 3, "the orphan result joins the summarized region");
    }

    // --- operator compaction: compact_session end-to-end ----------------------

    /// Scripted no-tools provider for `compact_session`: replays a fixed event
    /// script and counts invocations (so no-op paths can prove the model was
    /// never called).
    struct ScriptedCompactProvider {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        script: Vec<ocean_protocol::AssistantMessageEvent>,
    }
    #[async_trait]
    impl ocean_protocol::Provider for ScriptedCompactProvider {
        async fn stream(
            &self,
            _model: &ocean_protocol::Model,
            _ctx: &ocean_protocol::Context,
            _options: &ocean_protocol::StreamOptions,
        ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let events: Vec<ocean_protocol::Result<ocean_protocol::AssistantMessageEvent>> =
                self.script.clone().into_iter().map(Ok).collect();
            Ok(Box::pin(futures::stream::iter(events)))
        }
    }

    fn scripted_assistant(text: &str) -> ocean_protocol::AssistantMessage {
        ocean_protocol::AssistantMessage {
            content: vec![Content::text(text)],
            api: "test".into(),
            provider: "test".into(),
            model: "scripted".into(),
            usage: Default::default(),
            stop_reason: ocean_protocol::StopReason::Stop,
            error_message: None,
            timestamp: 0,
        }
    }

    /// Runtime with a ready fake-provider config plus a scripted compact
    /// provider; returns the call counter for no-op assertions.
    fn compact_runtime(
        name: &str,
        script: Vec<ocean_protocol::AssistantMessageEvent>,
    ) -> (AgentRuntime, Arc<std::sync::atomic::AtomicUsize>) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut rt = runtime(
            temp_config_dir(name),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        rt.test_env = Some(ProviderEnv {
            auth_file: Some(rt.config_dir.join("fixture-auth.json")),
            codex_auth_file: Some(rt.config_dir.join("fixture-codex-auth.json")),
            ..Default::default()
        });
        rt.test_compact_provider = Some(TestCompactProvider(Arc::new(ScriptedCompactProvider {
            calls: calls.clone(),
            script,
        })));
        (rt, calls)
    }

    /// Persist a session with the given transcript under the runtime's config
    /// dir, returning its id and on-disk path.
    fn seeded_session(rt: &AgentRuntime, messages: Vec<Message>) -> (SessionId, PathBuf) {
        let model = rt.snapshot().model.clone();
        let mut session = session::Session::new(&model);
        session.bind_workspace(Path::new("."));
        session.messages = messages;
        let path = session::save(&rt.config_dir, &session).expect("seed session");
        (session.id, path)
    }

    #[tokio::test]
    async fn compact_session_replaces_transcript_with_summary_and_protected_window() {
        let (rt, calls) = compact_runtime(
            "compact-happy",
            vec![
                ocean_protocol::AssistantMessageEvent::TextDelta {
                    content_index: 0,
                    delta: "SUMMARY OF THE OLD CONVERSATION".into(),
                },
                ocean_protocol::AssistantMessageEvent::Done {
                    reason: ocean_protocol::StopReason::Stop,
                    message: scripted_assistant(""),
                },
            ],
        );
        let original: Vec<Message> = (0..6).map(|_| big_user(200)).collect();
        let expected_split = compact_protected_split(&original, rt.snapshot().model.context_window);
        assert!(expected_split > 0, "fixture must actually need compaction");
        let (id, _path) = seeded_session(&rt, original.clone());
        let mut marked = session::load(&rt.config_dir, id).unwrap();
        AgentRuntime::mark_turn_started(
            &mut marked,
            RequestId::new_v4(),
            "latest ask",
            None,
            None,
            false,
            None,
            None,
        );
        marked.durable_turn.as_mut().unwrap().accepted_user_boundary = Some(original.len());
        session::save(&rt.config_dir, &marked).unwrap();

        let res = rt.compact_session(id).await.expect("compact runs");
        assert!(res.ok, "compact must succeed: {}", res.stderr);
        assert_eq!(res.elided_messages, expected_split as u64);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Reload FROM DISK: the atomic save is the observable contract.
        let saved = session::load(&rt.config_dir, id).expect("reload compacted session");
        assert_eq!(
            saved.messages.len(),
            2 + (original.len() - expected_split),
            "marker + summary + protected window"
        );
        let Message::User { content, .. } = &saved.messages[0] else {
            panic!("first message must be the compaction marker");
        };
        assert!(content[0]
            .as_text()
            .unwrap()
            .contains("The session was compacted"));
        let Message::Assistant(summary) = &saved.messages[1] else {
            panic!("second message must carry the summary");
        };
        assert_eq!(
            summary.content[0].as_text(),
            Some("SUMMARY OF THE OLD CONVERSATION")
        );
        assert_eq!(
            saved.durable_turn.as_ref().unwrap().accepted_user_boundary,
            Some(original.len() - expected_split + 2)
        );
        // A checkpoint removed with the prefix must never select the summary user.
        marked.durable_turn.as_mut().unwrap().accepted_user_boundary = Some(1);
        session::save(&rt.config_dir, &marked).unwrap();
        assert!(rt.compact_session(id).await.unwrap().ok);
        let removed = rt.session_detail(id).unwrap();
        assert_eq!(removed.durable_turn.unwrap().accepted_user_boundary, None);
        // The protected tail is the original suffix, verbatim.
        let tail = &saved.messages[2..];
        for (kept, orig) in tail.iter().zip(&original[expected_split..]) {
            assert_eq!(
                serde_json::to_string(kept).unwrap(),
                serde_json::to_string(orig).unwrap(),
                "protected messages must be byte-identical"
            );
        }
        let _ = std::fs::remove_dir_all(&rt.config_dir);
    }

    #[derive(Default)]
    struct CapturingCompactProvider {
        request: std::sync::Mutex<
            Option<(
                Model,
                ocean_protocol::Context,
                ocean_protocol::StreamOptions,
            )>,
        >,
    }

    #[async_trait]
    impl ocean_protocol::Provider for CapturingCompactProvider {
        async fn stream(
            &self,
            model: &Model,
            ctx: &ocean_protocol::Context,
            options: &ocean_protocol::StreamOptions,
        ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
            let mut options = options.clone();
            options.retry_observer = None; // Do not retain the turn's event sender.
            *self.request.lock().unwrap() = Some((model.clone(), ctx.clone(), options));
            Ok(Box::pin(futures::stream::iter(vec![Ok(
                ocean_protocol::AssistantMessageEvent::Done {
                    reason: StopReason::Stop,
                    message: scripted_assistant("bounded summary"),
                },
            )])))
        }
    }

    fn local_context_runtime(base_url: String) -> (tempfile::TempDir, AgentRuntime) {
        let dir = tempfile::tempdir().unwrap();
        let env = provider_env(&[
            ("OCEAN_MODEL", "llama-cpp/fixture"),
            ("OCEAN_LLAMA_CPP_BASE_URL", &base_url),
        ]);
        let config = resolve_provider_config(&env).unwrap();
        let rt = runtime_with_env(dir.path().to_path_buf(), config, Some(env));
        std::fs::create_dir_all(rt.config_dir.join("workspace")).unwrap();
        (dir, rt)
    }

    async fn local_context_fixture(window: Option<u32>) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("GET /props?model=fixture&autoload=false "));
            loop {
                line.clear();
                assert!(socket.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
            }
            let (status, body) = match window {
                Some(window) => (
                    "200 OK",
                    serde_json::json!({ "default_generation_settings": { "n_ctx": window } }),
                ),
                None => ("503 Service Unavailable", serde_json::json!({})),
            };
            let body = body.to_string();
            socket.get_mut().write_all(
                format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()
            ).await.unwrap();
        });
        (format!("http://{address}/v1"), server)
    }

    /// A stub local server that reports whether its one model takes images, on
    /// both Ollama's and llama.cpp's endpoint, and logs the request lines.
    async fn vision_stub(vision: bool) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let requests = log.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = String::new();
                let mut buffer = [0; 4096];
                // The head, then the small JSON body Ollama's lookup posts.
                while !(request.contains("\r\n\r\n")
                    && (request.starts_with("GET") || request.ends_with('}')))
                {
                    let read = socket.read(&mut buffer).await.unwrap();
                    if read == 0 {
                        break;
                    }
                    request.push_str(&String::from_utf8_lossy(&buffer[..read]));
                }
                let capabilities = if vision {
                    vec!["tools", "vision"]
                } else {
                    vec!["tools"]
                };
                let body = serde_json::json!({
                    "capabilities": capabilities,
                    "serving_context_length": 32_768,
                    "default_generation_settings": {"n_ctx": 32_768},
                    "modalities": {"vision": vision},
                })
                .to_string();
                requests.lock().unwrap().push(request);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (format!("http://{address}/v1"), log)
    }

    #[tokio::test]
    async fn local_context_probe_gives_pictures_only_to_models_that_take_them() {
        for vision in [true, false] {
            let (base, log) = vision_stub(vision).await;
            let peers = format!("desk={base}");
            for (route, base_key) in [
                ("ollama/m:tag", "OCEAN_OLLAMA_BASE_URL"),
                ("llama-cpp/m:tag", "OCEAN_LLAMA_CPP_BASE_URL"),
                ("mesh/m:tag@desk", "OCEAN_OLLAMA_BASE_URL"),
            ] {
                let refreshed = |extra: Vec<(&'static str, String)>| {
                    let mut env = provider_env(&[
                        ("OCEAN_MODEL", route),
                        (base_key, &base),
                        ("OCEAN_MESH_PEERS", &peers),
                    ]);
                    for (key, value) in extra {
                        env.vars.insert(key.into(), value);
                    }
                    async move {
                        let config = resolve_provider_config(&env).unwrap();
                        let dir = tempfile::tempdir().unwrap();
                        let rt = runtime_with_env(dir.path().into(), config, Some(env.clone()));
                        let mut state = rt.snapshot();
                        assert!(!state.model.supports_images);
                        state.refresh_local_context(&env).await;
                        state.model
                    }
                };
                let windows = (
                    "OCEAN_LOCAL_CONTEXT_WINDOWS",
                    format!(r#"{{"{route}":65536}}"#),
                );
                let sees = |on: bool| ("OCEAN_LOCAL_VISION", format!(r#"{{"{route}":{on}}}"#));

                let model = refreshed(vec![]).await;
                assert_eq!(model.supports_images, vision, "{route}");
                assert_eq!(model.context_window, 32_768, "{route}");
                // The peer is asked for its own model name.
                let request = log.lock().unwrap().pop().unwrap();
                assert!(!request.contains("@desk"), "{request}");

                // A configured window does not hide what the model can do.
                let model = refreshed(vec![windows.clone()]).await;
                assert_eq!(model.supports_images, vision, "{route}");
                assert_eq!(model.context_window, 65_536, "{route}");

                // The setting wins over the server, both ways.
                let model = refreshed(vec![sees(!vision)]).await;
                assert_eq!(model.supports_images, !vision, "{route}");
                // With both set there is nothing left to ask.
                log.lock().unwrap().clear();
                let model = refreshed(vec![windows, sees(!vision)]).await;
                assert_eq!(model.supports_images, !vision, "{route}");
                assert!(log.lock().unwrap().is_empty(), "{route}");
            }
        }
    }

    #[tokio::test]
    async fn a_compatible_server_takes_pictures_when_the_setting_says_so() {
        for (setting, expected) in [
            (r#"{"openai-compatible/m":true}"#, true),
            (r#"{"openai-compatible/other":true}"#, false),
        ] {
            let env = provider_env(&[
                ("OCEAN_PROVIDER", "openai-compatible"),
                ("OCEAN_MODEL", "m"),
                ("OCEAN_OPENAI_BASE_URL", "http://127.0.0.1:9/v1"),
                ("OCEAN_LOCAL_VISION", setting),
            ]);
            let dir = tempfile::tempdir().unwrap();
            let config = resolve_provider_config(&env).unwrap();
            let rt = runtime_with_env(dir.path().into(), config, Some(env.clone()));
            let mut state = rt.snapshot();
            state.refresh_local_context(&env).await;
            assert_eq!(state.model.supports_images, expected, "{setting}");
        }
    }

    #[tokio::test]
    async fn local_context_probe_failure_keeps_old_tool_output_in_resumed_chat() {
        let (base, server) = local_context_fixture(None).await;
        let (_dir, mut rt) = local_context_runtime(base);
        rt.test_dispatch_status.insert("llama-cpp", 503);
        let mut req = provider_refusal_prompt(&rt);
        req.client_type = Some("surface-web".into());
        let body = "old tool output ".repeat(3_000);
        let model = rt.snapshot().model;
        let mut stored = session::Session::new(&model);
        stored.bind_workspace(Path::new(&req.cwd));
        let mut call = scripted_assistant("");
        call.content = vec![Content::ToolCall {
            id: "previous-call".into(),
            name: "read".into(),
            arguments: serde_json::json!({}),
            thought_signature: None,
        }];
        stored.messages = vec![
            Message::user_text("read fixture"),
            Message::Assistant(call),
            Message::ToolResult(ocean_protocol::ToolResultMessage {
                tool_call_id: "previous-call".into(),
                tool_name: "read".into(),
                content: vec![Content::text(&body)],
                is_error: false,
                timestamp: 0,
            }),
            big_user(16_000),
        ];
        assert_eq!(compact_history(&mut stored.messages.clone(), 16_384), 1);
        session::save(&rt.config_dir, &stored).unwrap();
        req.session_id = Some(stored.id);
        req.create_if_missing = false;
        let response = rt.prompt(req, PromptControl::yolo(false)).await;
        assert!(!response.ok);
        tokio::time::timeout(std::time::Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
        let saved = session::load(&rt.config_dir, stored.id).unwrap();
        assert!(
            saved.messages.len() > stored.messages.len(),
            "turn was durably accepted"
        );
        let Message::ToolResult(result) = &saved.messages[2] else {
            panic!("stored result missing");
        };
        assert_eq!(result.content[0].as_text(), Some(body.as_str()));
    }

    #[tokio::test]
    async fn local_context_manual_compaction_uses_the_served_window() {
        let (base, server) = local_context_fixture(Some(65_536)).await;
        let (_dir, mut rt) = local_context_runtime(base);
        let provider = Arc::new(CapturingCompactProvider::default());
        rt.test_compact_provider = Some(TestCompactProvider(provider.clone()));
        let history = (0..8).map(|_| big_user(2_200)).collect::<Vec<_>>();
        assert!(compact_protected_split(&history, 16_384) > 0);
        let (id, _) = seeded_session(&rt, history);
        let result = rt.compact_session(id).await.unwrap();
        assert!(result.ok, "{}", result.stderr);
        assert_eq!(result.elided_messages, 0);
        assert!(provider.request.lock().unwrap().is_none());
        tokio::time::timeout(std::time::Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
    }

    async fn assert_compaction_refuses_missing_source(name: &str, original: Vec<Message>) {
        let (mut rt, _) = compact_runtime(name, Vec::new());
        {
            let mut state = rt.state.write().unwrap();
            state.model.context_window = 2_000;
            state.model.max_tokens = 800;
        }
        let provider = Arc::new(CapturingCompactProvider::default());
        rt.test_compact_provider = Some(TestCompactProvider(provider.clone()));
        assert!(compact_protected_split(&original, 2_000) > 0);
        let (id, path) = seeded_session(&rt, original);
        let before = std::fs::read(&path).unwrap();
        let res = rt.compact_session(id).await.unwrap();
        assert!(
            !res.ok,
            "must refuse, but provider saw {} messages and storage changed: {}",
            provider
                .request
                .lock()
                .unwrap()
                .as_ref()
                .map_or(0, |(_, ctx, _)| ctx.messages.len()),
            std::fs::read(&path).unwrap() != before
        );
        assert!(
            res.stderr.contains("complete conversation"),
            "{}",
            res.stderr
        );
        assert_eq!(res.elided_messages, 0);
        assert!(
            provider.request.lock().unwrap().is_none(),
            "refuse before dispatch"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "preserve exact session bytes"
        );
        let _ = std::fs::remove_dir_all(&rt.config_dir);
    }

    #[tokio::test]
    async fn compact_session_refuses_instruction_only_source() {
        assert_compaction_refuses_missing_source(
            "compact-no-source",
            vec![
                Message::user_text("old fact that must survive"),
                big_user(40_000),
            ],
        )
        .await;
    }

    #[tokio::test]
    async fn compact_session_refuses_partial_source_coverage() {
        let mut original = vec![big_user(20_000)];
        original.extend((0..8).map(|_| big_user(600)));
        assert_compaction_refuses_missing_source("compact-partial-source", original).await;
    }

    #[tokio::test]
    async fn compact_session_refuses_oversized_tool_arguments() {
        let mut call = scripted_assistant("");
        call.content = vec![Content::ToolCall {
            id: "oversized-call".into(),
            name: "read".into(),
            arguments: serde_json::json!({"pad": "x".repeat(40_000)}),
            thought_signature: None,
        }];
        let mut original = vec![
            Message::Assistant(call),
            Message::ToolResult(ocean_protocol::ToolResultMessage {
                tool_call_id: "oversized-call".into(),
                tool_name: "read".into(),
                content: vec![Content::text("small result")],
                is_error: false,
                timestamp: 0,
            }),
        ];
        original.extend((0..8).map(|_| big_user(600)));
        assert_compaction_refuses_missing_source("compact-tool-source", original).await;
    }

    #[tokio::test]
    async fn compact_session_fitting_tool_arguments_reserves_summary_output() {
        let (mut rt, _) = compact_runtime("compact-trim", Vec::new());
        {
            let mut state = rt.state.write().unwrap();
            state.model.context_window = 2_000;
            state.model.max_tokens = 800;
        }
        let provider = Arc::new(CapturingCompactProvider::default());
        rt.test_compact_provider = Some(TestCompactProvider(provider.clone()));
        let mut call = scripted_assistant("");
        call.content = vec![Content::ToolCall {
            id: "oversized-call".into(),
            name: "read".into(),
            arguments: serde_json::json!({"pad": "x".repeat(400)}),
            thought_signature: None,
        }];
        let result = Message::ToolResult(ocean_protocol::ToolResultMessage {
            tool_call_id: "oversized-call".into(),
            tool_name: "read".into(),
            content: vec![Content::text("small result")],
            is_error: false,
            timestamp: 0,
        });
        let mut original = vec![Message::Assistant(call), result];
        original.extend((0..4).map(|_| big_user(600)));
        let split = compact_protected_split(&original, 2_000);
        let (id, _) = seeded_session(&rt, original.clone());
        let res = rt.compact_session(id).await.unwrap();
        assert!(res.ok, "{}", res.stderr);
        let request = provider.request.lock().unwrap();
        let (model, ctx, options) = request.as_ref().expect("provider called");
        assert_eq!(options.max_tokens, Some(200));
        let mut untrimmed = original.clone();
        let instruction = ctx.messages.last().expect("summary instruction");
        let Message::User { content, .. } = instruction else {
            panic!("summary request must end on a user instruction");
        };
        assert_eq!(
            content[0].as_text(),
            Some("Summarize the conversation above now, following the system instructions.")
        );
        untrimmed.push(instruction.clone());
        let expected = ocean_runtime::agent_loop::trim_to_context_window(
            &untrimmed,
            ctx.system_prompt.as_deref().unwrap(),
            model.context_window,
            200,
        );
        assert_eq!(
            serde_json::to_value(&ctx.messages).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
        assert_eq!(
            ctx.messages.len(),
            untrimmed.len(),
            "all source messages supplied"
        );
        assert!(ctx
            .messages
            .iter()
            .any(|m| matches!(m, Message::ToolResult(_))));
        let tokens: usize = ctx.messages.iter().map(estimate_message_tokens).sum();
        assert!(
            tokens + estimate_tokens(&ctx.system_prompt.as_deref().unwrap()) + 200 + 100 <= 2_000
        );
        assert_eq!(
            serde_json::to_value(ctx.messages.last()).unwrap(),
            serde_json::to_value(untrimmed.last()).unwrap()
        );
        let saved = session::load(&rt.config_dir, id).unwrap();
        assert_eq!(
            serde_json::to_value(&saved.messages[2..]).unwrap(),
            serde_json::to_value(&original[split..]).unwrap()
        );
        let _ = std::fs::remove_dir_all(&rt.config_dir);
    }

    /// A row of `provider` with much more reasoning than text.
    fn reasoned_answer(provider: &str, text: &str, reasoning_chars: usize) -> Message {
        let mut answer = scripted_assistant(text);
        answer.provider = provider.into();
        answer.content.insert(
            0,
            Content::Thinking {
                thinking: "r".repeat(reasoning_chars),
                thinking_signature: None,
            },
        );
        Message::Assistant(answer)
    }

    #[tokio::test]
    async fn compact_session_leaves_deepseek_reasoning_out_of_its_budget() {
        for (provider_id, model) in [
            (ProviderId::DeepSeek, "deepseek-flash"),
            (ProviderId::Glm, "glm-5.2"),
        ] {
            let (mut rt, _) = compact_runtime("compact-deepseek-reasoning", Vec::new());
            {
                let mut state = rt.state.write().unwrap();
                state.provider_config = provider_config(provider_id, model, true);
                state.model.context_window = 2_000;
                state.model.max_tokens = 800;
            }
            let provider = Arc::new(CapturingCompactProvider::default());
            rt.test_compact_provider = Some(TestCompactProvider(provider.clone()));
            let mut original = vec![
                Message::user_text("old ask"),
                reasoned_answer("deepseek", "old answer", 40_000),
            ];
            original.extend((0..4).map(|_| big_user(600)));
            let (id, _) = seeded_session(&rt, original);

            let res = rt.compact_session(id).await.unwrap();
            assert!(res.ok, "{model}: {}", res.stderr);
            let request = provider.request.lock().unwrap();
            let (_, ctx, _) = request.as_ref().expect("provider called");
            let Message::Assistant(sent) = &ctx.messages[1] else {
                panic!("the old answer must be summarized");
            };
            assert_eq!(sent.content, vec![Content::text("old answer")]);
            let _ = std::fs::remove_dir_all(&rt.config_dir);
        }
    }

    /// Reasoning that the selected model never receives must not push recent
    /// rows out of the part that a compaction keeps word for word.
    #[tokio::test]
    async fn compact_session_keeps_recent_reasoned_rows_after_a_model_switch() {
        for (rows_from, provider_id, model) in [
            ("deepseek", ProviderId::Glm, "glm-5.2"),
            ("anthropic", ProviderId::DeepSeek, "deepseek-flash"),
        ] {
            let (mut rt, _) = compact_runtime("compact-after-switch", Vec::new());
            {
                let mut state = rt.state.write().unwrap();
                state.provider_config = provider_config(provider_id, model, true);
                state.model.context_window = 2_000;
                state.model.max_tokens = 800;
            }
            let provider = Arc::new(CapturingCompactProvider::default());
            rt.test_compact_provider = Some(TestCompactProvider(provider));
            let recent = [
                reasoned_answer(rows_from, "recent answer", 40_000),
                Message::user_text("recent ask"),
            ];
            let mut original: Vec<_> = (0..4).map(|_| big_user(1_300)).collect();
            original.extend(recent.clone());
            let (id, _) = seeded_session(&rt, original);

            let res = rt.compact_session(id).await.unwrap();
            assert!(res.ok, "{model}: {}", res.stderr);
            assert_eq!(res.elided_messages, 4, "{model}");
            // The saved rows keep the reasoning for their own provider.
            let saved = session::load(&rt.config_dir, id).unwrap();
            assert_eq!(
                serde_json::to_value(&saved.messages[2..]).unwrap(),
                serde_json::to_value(recent).unwrap()
            );
            let _ = std::fs::remove_dir_all(&rt.config_dir);
        }
    }

    /// Stored reasoning that a request does not carry must not cost the chat
    /// its old messages or tool results: DeepSeek's at another provider, another
    /// provider's at DeepSeek, and DeepSeek's own with thinking off. The saved
    /// chat keeps it for the next turn that sends it back.
    #[tokio::test]
    async fn unsent_reasoning_does_not_count_against_the_context_window() {
        let deepseek = || provider_config(ProviderId::DeepSeek, "deepseek-flash", true);
        let anthropic = || provider_config(ProviderId::Anthropic, "claude-haiku-4-5", true);
        let off = Some(ocean_protocol::ThinkingLevel::Off);
        // The last case is the opposite: DeepSeek gets its own reasoning back.
        // All of it fits there, so nothing may be dropped either.
        for (rows_from, route, level, window, reasoning_sent) in [
            ("deepseek", anthropic(), None, 200_000, false),
            ("anthropic", deepseek(), None, 200_000, false),
            ("deepseek", deepseek(), off, 200_000, false),
            ("deepseek", deepseek(), None, 1_000_000, true),
        ] {
            for client_type in [None, Some("tui".to_string())] {
                let case = format!(
                    "{rows_from} rows to {}, {level:?}, {client_type:?}",
                    route.selection.model
                );
                let dir = tempfile::tempdir().unwrap();
                let mut rt =
                    runtime_with_env(dir.path().into(), route.clone(), Some(provider_env(&[])));
                rt.state.write().unwrap().model.context_window = window;
                let provider = Arc::new(CapturingCompactProvider::default());
                rt.test_turn_provider = Some(TestCompactProvider(provider.clone()));

                let mut call = scripted_assistant("");
                call.provider = rows_from.into();
                call.content = vec![Content::ToolCall {
                    id: "old-call".into(),
                    name: "read".into(),
                    arguments: serde_json::json!({}),
                    thought_signature: None,
                }];
                let tool_output = "old tool output ".repeat(100);
                let mut original = vec![
                    Message::user_text("fact 0"),
                    Message::Assistant(call),
                    Message::ToolResult(ocean_protocol::ToolResultMessage {
                        tool_call_id: "old-call".into(),
                        tool_name: "read".into(),
                        content: vec![Content::text(&tool_output)],
                        is_error: false,
                        timestamp: 0,
                    }),
                ];
                for turn in 1..=4 {
                    original.push(reasoned_answer(rows_from, "noted", 200_000));
                    original.push(Message::user_text(format!("fact {turn}")));
                }
                original.push(reasoned_answer(rows_from, "noted", 200_000));
                let (id, _) = seeded_session(&rt, original.clone());

                let mut req = prompt_req("which facts?", Some(id));
                req.cwd = dir.path().display().to_string();
                req.client_type = client_type.clone();
                let control = PromptControl::yolo(false).with_thinking_level(level);
                let res = rt.prompt(req, control).await;
                assert!(res.ok, "{case}: {}", res.stderr);

                let request = provider.request.lock().unwrap();
                let (_, ctx, _) = request.as_ref().expect("provider called");
                let sent = serde_json::to_string(&ctx.messages).unwrap();
                assert_eq!(ctx.messages.len(), original.len() + 1, "{case}");
                assert!(sent.contains(&tool_output), "{case}");
                assert_eq!(sent.contains("rrrr"), reasoning_sent, "{case}");

                let saved = session::load(&rt.config_dir, id).unwrap();
                assert!(
                    serde_json::to_value(&saved.messages[..original.len()]).unwrap()
                        == serde_json::to_value(&original).unwrap(),
                    "{case}: the saved chat changed"
                );
            }
        }
    }

    #[tokio::test]
    async fn compact_session_uses_pinned_model_limits_and_credentials() {
        let (mut rt, _) = compact_runtime("compact-pinned", Vec::new());
        rt.test_env = Some(provider_env(&[(
            "DEEPSEEK_API_KEY",
            "hermetic-compact-key",
        )]));
        let provider = Arc::new(CapturingCompactProvider::default());
        rt.test_compact_provider = Some(TestCompactProvider(provider.clone()));
        let original: Vec<_> = (0..30).map(|_| big_user(600)).collect();
        let (id, _) = seeded_session(&rt, original.clone());
        let mut session = session::load(&rt.config_dir, id).unwrap();
        session.model = "deepseek-v4-pro".into();
        session.provider = "deepseek".into();
        session.config_revision = 1;
        session::save(&rt.config_dir, &session).unwrap();
        let pinned = rt
            .resolve_state_for_model("deepseek/deepseek-v4-pro")
            .unwrap();
        let split = compact_protected_split(&original, pinned.model.context_window);
        assert_ne!(
            split,
            compact_protected_split(&original, rt.snapshot().model.context_window)
        );
        let res = rt.compact_session(id).await.unwrap();
        assert!(res.ok, "{}", res.stderr);
        assert_eq!(res.elided_messages, split as u64);
        let request = provider.request.lock().unwrap();
        let (model, _, options) = request.as_ref().expect("provider called");
        assert_eq!(model.id, pinned.model.id);
        assert_eq!(model.context_window, pinned.model.context_window);
        assert_eq!(options.max_tokens, Some(pinned.model.max_tokens / 4));
        assert_eq!(options.api_key.as_deref(), Some("hermetic-compact-key"));
        assert_eq!(
            options.base_url.as_deref(),
            Some(pinned.provider_config.selection.base_url.as_str())
        );
        assert_eq!(
            rt.snapshot().model.id,
            "fake-ok",
            "global selection unchanged"
        );
        let saved = session::load(&rt.config_dir, id).unwrap();
        assert_eq!(saved.model, "deepseek-v4-pro");
        assert_eq!(saved.config_revision, 1);
        let _ = std::fs::remove_dir_all(&rt.config_dir);
    }

    #[tokio::test]
    async fn compact_session_unresolvable_pin_leaves_transcript_untouched() {
        let (mut rt, calls) = compact_runtime("compact-bad-pin", Vec::new());
        rt.test_env = Some(provider_env(&[]));
        let (id, path) = seeded_session(&rt, (0..30).map(|_| big_user(600)).collect());
        let mut session = session::load(&rt.config_dir, id).unwrap();
        session.model = "not-a-real-compact-model".into();
        session.config_revision = 1;
        session::save(&rt.config_dir, &session).unwrap();
        let before = std::fs::read(&path).unwrap();
        let res = rt.compact_session(id).await.unwrap();
        assert!(!res.ok);
        assert!(
            res.stderr.contains("failed to resolve model"),
            "{}",
            res.stderr
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&rt.config_dir);
    }

    #[tokio::test]
    async fn compact_session_unknown_session_is_a_clean_error() {
        let (rt, calls) = compact_runtime("compact-unknown", Vec::new());
        let res = rt
            .compact_session(SessionId::new_v4())
            .await
            .expect("unknown session is a response, not an Err");
        assert!(!res.ok);
        assert_eq!(res.stderr, "session not found");
        assert_eq!(res.elided_messages, 0);
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no model call for an unknown session"
        );
        let _ = std::fs::remove_dir_all(&rt.config_dir);
    }

    #[tokio::test]
    async fn compact_session_corrupt_session_errors_without_wiping() {
        let (rt, calls) = compact_runtime("compact-corrupt", Vec::new());
        let (id, path) = seeded_session(&rt, vec![big_user(600)]);
        std::fs::write(&path, "{ not json").expect("corrupt the session file");

        let err = rt
            .compact_session(id)
            .await
            .expect_err("corrupt storage must be an Err, never a fresh session");
        assert!(!err.to_string().is_empty());
        assert_eq!(
            std::fs::read_to_string(&path).expect("file still present"),
            "{ not json",
            "a corrupt session file must never be wiped or rewritten"
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&rt.config_dir);
    }

    #[tokio::test]
    async fn compact_session_short_session_is_a_noop_without_a_model_call() {
        let (rt, calls) = compact_runtime("compact-short", Vec::new());
        let original = vec![Message::user_text("hi"), Message::user_text("there")];
        let (id, _path) = seeded_session(&rt, original.clone());

        let res = rt.compact_session(id).await.expect("noop compact runs");
        assert!(res.ok);
        assert_eq!(res.elided_messages, 0);
        assert!(res.stderr.contains("nothing to compact"));
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a fully-protected transcript must not spend a model call"
        );
        let saved = session::load(&rt.config_dir, id).expect("reload");
        assert_eq!(saved.messages.len(), original.len(), "transcript untouched");
        let _ = std::fs::remove_dir_all(&rt.config_dir);
    }

    #[tokio::test]
    async fn try_compact_rejects_busy_session_but_not_a_different_session() {
        let (rt, _calls) = compact_runtime("compact-busy", Vec::new());
        let (busy_id, _) = seeded_session(&rt, vec![Message::user_text("busy")]);
        let (other_id, _) = seeded_session(&rt, vec![Message::user_text("other")]);
        let lease = rt.try_session_operation(busy_id).expect("first lease");

        assert_eq!(
            rt.try_compact_session(busy_id).await.unwrap_err(),
            SessionOperationBusy
        );
        let other = rt
            .try_compact_session(other_id)
            .await
            .expect("different session is independent")
            .expect("other compact runs");
        assert!(other.ok);
        drop(lease);
        let retry = rt
            .try_compact_session(busy_id)
            .await
            .expect("released session admits")
            .expect("retry runs");
        assert!(retry.ok);
        let _ = std::fs::remove_dir_all(&rt.config_dir);
    }

    #[tokio::test]
    async fn compact_session_provider_error_leaves_transcript_untouched() {
        let mut error = scripted_assistant("");
        error.stop_reason = ocean_protocol::StopReason::Error;
        error.error_message = Some("boom".into());
        let (rt, _calls) = compact_runtime(
            "compact-provider-error",
            vec![ocean_protocol::AssistantMessageEvent::Error {
                reason: ocean_protocol::StopReason::Error,
                error,
            }],
        );
        let original: Vec<Message> = (0..6).map(|_| big_user(200)).collect();
        let (id, _path) = seeded_session(&rt, original.clone());

        let res = rt.compact_session(id).await.expect("error is a response");
        assert!(!res.ok);
        assert_eq!(res.stderr, "boom");
        assert_eq!(res.elided_messages, 0);
        let saved = session::load(&rt.config_dir, id).expect("reload");
        assert_eq!(
            saved.messages.len(),
            original.len(),
            "a failed compact must leave the transcript untouched"
        );
        let _ = std::fs::remove_dir_all(&rt.config_dir);
    }

    #[cfg(unix)]
    #[test]
    fn agent_capability_process_probe_child() {
        use std::io::{BufRead, Write};

        if std::env::var_os("OCEAN_AGENT_PROCESS_PROBE").is_none() {
            return;
        }

        let observation_path =
            std::env::var_os("OCEAN_AGENT_PROCESS_OBSERVATION").expect("probe observation path");
        let observation = serde_json::json!({
            "pwd": std::env::var("PWD").ok(),
            "cwd": std::env::current_dir()
                .expect("probe current dir")
                .to_string_lossy(),
            "explicit_env": std::env::var("OCEAN_AGENT_EXPLICIT_ENV").ok(),
            "ambient_home": std::env::var("HOME").ok(),
        });
        std::fs::write(observation_path, serde_json::to_vec(&observation).unwrap()).unwrap();

        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        let response = serde_json::json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "result": { "tools": [] }
        });
        let mut stdout = std::io::stdout();
        writeln!(stdout, "\n{response}").unwrap();
        stdout.flush().unwrap();
    }

    #[cfg(unix)]
    fn process_probe_capability(
        observation: &Path,
        cwd: Option<&str>,
    ) -> agentdir::SubprocessCapability {
        let mut env = std::collections::BTreeMap::new();
        env.insert("OCEAN_AGENT_PROCESS_PROBE".to_string(), "1".to_string());
        env.insert(
            "OCEAN_AGENT_PROCESS_OBSERVATION".to_string(),
            observation.to_string_lossy().into_owned(),
        );
        env.insert(
            "OCEAN_AGENT_EXPLICIT_ENV".to_string(),
            "explicit-value".to_string(),
        );
        agentdir::SubprocessCapability {
            name: Some("cwd-probe".to_string()),
            command: std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            args: vec![
                "--exact".to_string(),
                "tests::agent_capability_process_probe_child".to_string(),
                "--nocapture".to_string(),
                "--test-threads=1".to_string(),
            ],
            cwd: cwd.map(str::to_string),
            env,
        }
    }

    #[cfg(unix)]
    async fn assert_agent_process_context(agent_root: &Path, cwd: Option<&str>, expected: &Path) {
        assert!(
            std::env::var_os("HOME").is_some(),
            "test requires an ambient parent variable"
        );
        let observation = agent_root.join("observation.json");
        let cap = process_probe_capability(&observation, cwd);

        let providers = build_agent_capability_providers(
            &[cap],
            agent_root,
            Default::default(),
            &OwnedPlugins::default(),
        )
        .await;
        assert_eq!(providers.len(), 1, "probe capability must bind");
        let observed: Value =
            serde_json::from_slice(&std::fs::read(&observation).unwrap()).unwrap();
        let expected = std::fs::canonicalize(expected).unwrap();
        assert_eq!(observed["pwd"], expected.to_string_lossy().as_ref());
        assert_eq!(observed["cwd"], expected.to_string_lossy().as_ref());
        assert_eq!(observed["explicit_env"], "explicit-value");
        assert!(
            observed["ambient_home"].is_null(),
            "arbitrary ambient parent environment must not reach the child"
        );
        drop(providers);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agent_subprocess_omitted_cwd_uses_canonical_agent_root() {
        let agent_root = temp_config_dir("agent-cap-default-cwd");
        std::fs::create_dir_all(&agent_root).unwrap();
        assert_agent_process_context(&agent_root, None, &agent_root).await;
        let _ = std::fs::remove_dir_all(agent_root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agent_subprocess_relative_cwd_changes_real_cwd_and_pwd() {
        let agent_root = temp_config_dir("agent-cap-relative-cwd");
        let declared_cwd = agent_root.join("declared-cwd");
        std::fs::create_dir_all(&declared_cwd).unwrap();
        assert_agent_process_context(&agent_root, Some("declared-cwd"), &declared_cwd).await;
        let _ = std::fs::remove_dir_all(agent_root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agent_subprocess_invalid_cwd_is_skipped_fail_soft() {
        let agent_root = temp_config_dir("agent-cap-invalid-cwd");
        std::fs::create_dir_all(&agent_root).unwrap();
        let observation = agent_root.join("observation.json");
        let cap = process_probe_capability(&observation, Some("missing"));

        let providers = build_agent_capability_providers(
            &[cap],
            &agent_root,
            Default::default(),
            &OwnedPlugins::default(),
        )
        .await;
        assert!(providers.is_empty());
        assert!(
            !observation.exists(),
            "invalid cwd must not launch the child"
        );
        let _ = std::fs::remove_dir_all(agent_root);
    }

    /// Write a tiny stdio "plugin" — a shell script that speaks the same
    /// JSON-RPC wire as `ocean-plugin`'s echo_plugin: it answers `list_tools`
    /// with one `echo` tool and `invoke_tool` by echoing the args back. Returns
    /// the script path (made executable). Used so the discovery test exercises a
    /// real subprocess plugin without depending on another crate's test binary.
    fn write_echo_plugin_script(dir: &Path) -> PathBuf {
        let script = dir.join("echo-plugin.sh");
        let body = r#"#!/usr/bin/env bash
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s' "$line" | sed -n 's/.*"id":[[:space:]]*\([0-9]*\).*/\1/p')
  case "$line" in
    *list_tools*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"Echo the args back","inputSchema":{"type":"object"}}]}}\n' "$id"
      ;;
    *invoke_tool*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"echoed":true}}\n' "$id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"method not found"}}\n' "$id"
      ;;
  esac
done
"#;
        std::fs::write(&script, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).unwrap();
        }
        script
    }

    // OCEAN-110: a plugin discovered under <config_dir>/plugins must have its
    // declared tool surface into the capability registry, namespaced
    // plugin__<name>__<tool>, alongside the built-ins. Proves the daemon now
    // actually loads plugins + contributes their tools.
    #[tokio::test]
    async fn discovers_plugin_and_its_tool_appears_in_registry() {
        let config_dir = temp_config_dir("plugin-discovery");
        let plugin_dir = config_dir.join(PLUGINS_DIRNAME).join("echo-pack");
        std::fs::create_dir_all(&plugin_dir).unwrap();

        let script = write_echo_plugin_script(&plugin_dir);
        // Manifest points entry at the script (relative to the plugin dir).
        let manifest = format!(
            "name = \"echo-pack\"\nversion = \"0.1.0\"\nentry = \"{}\"\n\n[[tool]]\nname = \"echo\"\ndescription = \"Echo the args back\"\n",
            script.file_name().unwrap().to_string_lossy()
        );
        std::fs::write(plugin_dir.join("plugin.toml"), manifest).unwrap();

        let owned = OwnedPlugins::default();
        let providers = discover_plugin_providers(&config_dir, &owned).await;
        assert_eq!(providers.len(), 1, "exactly one plugin discovered");

        // Compose with built-ins and assert the namespaced tool is present and
        // gated (plugin tools require permission).
        let mut all: Vec<Arc<dyn CapabilityProvider>> = vec![Arc::new(BuiltinProvider::new())];
        all.extend(providers);
        let registry = CapabilityRegistry::new(all);
        let tools = registry.tools_for_session(&SessionContext::default()).await;
        let echo = tools
            .iter()
            .find(|t| t.name() == "plugin__echo-pack__echo")
            .expect("plugin tool namespaced into registry");
        assert!(
            echo.requires_permission(),
            "plugin tools must be permission-gated"
        );
        assert!(
            tools.iter().any(|t| t.name() == "bash"),
            "built-ins still present"
        );

        let processes = owned.inner.lock().unwrap().processes.clone();
        assert_eq!(processes.len(), 1);
        owned.shutdown().await.unwrap();
        assert!(processes[0].exit_receipt().unwrap().status.success());
        let _ = std::fs::remove_dir_all(config_dir);
    }

    // A2 — folder-as-agent capability binding. A fixture agent folder that
    // declares a tier-1 `[[subprocess_capability]]` must have its tool folded
    // into the resolved registry, namespaced `plugin__<name>__<tool>` and
    // permission-gated, alongside the built-ins — the whole point of A2. Resolves
    // the agent through `agentdir` for real so the parse + bind path is exercised
    // end-to-end, then merges the agent providers on top of the built-ins exactly
    // as `run_prompt` does.
    #[tokio::test]
    async fn agent_subprocess_capability_tool_appears_in_registry() {
        let agents_root = temp_config_dir("agent-cap-bind");
        let agent_dir = agents_root.join("scraper");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(agent_dir.join("instructions.md"), "You scrape.\n").unwrap();
        let script = write_echo_plugin_script(&agent_dir);
        // The capability command is RELATIVE to the agent folder — the binder must
        // resolve it against `def.root` for the spawn to succeed.
        let agent_toml = format!(
            "description = \"scraper\"\n\n[[subprocess_capability]]\nname = \"scrape\"\ncommand = \"{}\"\n",
            script.file_name().unwrap().to_string_lossy()
        );
        std::fs::write(agent_dir.join("agent.toml"), agent_toml).unwrap();

        let def = agentdir::resolve(&agents_root, "scraper").expect("agent resolves");
        assert_eq!(def.config.subprocess_capabilities.len(), 1);

        let providers = build_agent_capability_providers(
            &def.config.subprocess_capabilities,
            &def.root,
            Default::default(),
            &OwnedPlugins::default(),
        )
        .await;
        assert_eq!(providers.len(), 1, "exactly one capability bound");

        // Layer the agent's providers on top of the built-ins, as run_prompt does.
        let mut all: Vec<Arc<dyn CapabilityProvider>> = vec![Arc::new(BuiltinProvider::new())];
        all.extend(providers);
        let registry = CapabilityRegistry::new(all);
        let tools = registry.tools_for_session(&SessionContext::default()).await;

        let echo = tools
            .iter()
            .find(|t| t.name() == "plugin__scrape__echo")
            .expect("agent capability tool namespaced into registry");
        assert!(
            echo.requires_permission(),
            "capability tools must be permission-gated"
        );
        assert!(
            tools.iter().any(|t| t.name() == "bash"),
            "built-ins still present alongside the capability"
        );

        let _ = std::fs::remove_dir_all(agents_root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agent_subprocess_capability_duplicate_tool_does_not_spawn() {
        let root = temp_config_dir("agent-cap-duplicate");
        std::fs::create_dir_all(&root).unwrap();
        let script = write_echo_plugin_script(&root);
        let marker = root.join("duplicate-started");
        let duplicate = agentdir::SubprocessCapability {
            name: Some("scrape".into()),
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "touch \"$1\"; exec \"$2\"".into(),
                "duplicate".into(),
                marker.to_string_lossy().into_owned(),
                script.to_string_lossy().into_owned(),
            ],
            ..Default::default()
        };
        let owned = OwnedPlugins::default();

        // A tool from the global registry already occupies this namespace.
        let providers = build_agent_capability_providers(
            std::slice::from_ref(&duplicate),
            &root,
            ["plugin__scrape__echo".to_owned()].into(),
            &owned,
        )
        .await;
        assert!(providers.is_empty());
        assert!(owned.inner.lock().unwrap().processes.is_empty());

        // The first declaration in a turn also reserves the namespace.
        let first = agentdir::SubprocessCapability {
            command: script.to_string_lossy().into_owned(),
            args: Vec::new(),
            ..duplicate.clone()
        };
        let providers = build_agent_capability_providers(
            &[first, duplicate],
            &root,
            Default::default(),
            &owned,
        )
        .await;
        assert_eq!(providers.len(), 1);
        let processes = owned.inner.lock().unwrap().processes.clone();
        assert_eq!(processes.len(), 1);
        assert!(processes[0].exit_receipt().is_none());
        owned.shutdown().await.unwrap();
        assert!(processes[0].exit_receipt().unwrap().status.success());
        assert!(owned
            .launch(|| panic!("shutdown must fence launches"))
            .is_err());
        assert!(!marker.exists(), "duplicate executed its startup command");
        let _ = std::fs::remove_dir_all(root);
    }

    // A2 fail-soft — a capability whose command can't spawn is logged and skipped;
    // the turn still resolves with the FULL built-in toolset intact. This is the
    // guarantee that a broken agent.toml capability never kills a turn. Mirrors the
    // model-honoring fail-soft posture (a bad agent model falls back, never fails).
    #[tokio::test]
    async fn broken_agent_capability_is_skipped_turn_still_resolves() {
        let agents_root = temp_config_dir("agent-cap-broken");
        let agent_dir = agents_root.join("broken");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::write(agent_dir.join("instructions.md"), "You do stuff.\n").unwrap();
        // A command that does not exist anywhere → spawn fails at launch.
        std::fs::write(
            agent_dir.join("agent.toml"),
            "description = \"broken\"\n\n[[subprocess_capability]]\nname = \"nope\"\ncommand = \"./definitely-not-a-real-binary-xyz\"\n",
        )
        .unwrap();

        let def = agentdir::resolve(&agents_root, "broken").expect("agent resolves");
        let providers = build_agent_capability_providers(
            &def.config.subprocess_capabilities,
            &def.root,
            Default::default(),
            &OwnedPlugins::default(),
        )
        .await;
        assert!(
            providers.is_empty(),
            "a capability that can't spawn is skipped, not bound"
        );

        // The turn's toolset is unaffected: built-ins remain the full set.
        let mut all: Vec<Arc<dyn CapabilityProvider>> = vec![Arc::new(BuiltinProvider::new())];
        all.extend(providers);
        let registry = CapabilityRegistry::new(all);
        let tools = registry.tools_for_session(&SessionContext::default()).await;
        assert!(
            tools.iter().any(|t| t.name() == "bash"),
            "built-ins intact after a broken capability is skipped"
        );

        let _ = std::fs::remove_dir_all(agents_root);
    }

    // Missing plugins dir → no plugins, no error, unchanged behavior.
    #[tokio::test]
    async fn missing_plugins_dir_yields_no_providers() {
        let config_dir = temp_config_dir("plugin-missing-dir");
        // config_dir intentionally not created.
        let providers = discover_plugin_providers(&config_dir, &OwnedPlugins::default()).await;
        assert!(providers.is_empty(), "no plugins dir → no providers");
    }

    /// Both the initial runtime and fully assembled production registry use
    /// the owned config root; no provider calls or external tools are needed.
    #[tokio::test]
    async fn production_registry_artifacts_survive_restart() {
        let state = tempfile::tempdir().unwrap();
        persist_last_model(state.path(), "claude-code/claude-sonnet-4-6");
        let source = state.path().join("output.txt");
        std::fs::write(&source, "production artifact line\n".repeat(1_500)).unwrap();
        let ctx = SessionContext {
            cwd: state.path().to_path_buf(),
            session_id: Some("production-artifact-fixture".into()),
            artifacts: true,
            hashline: false,
            code_intelligence: false,
            ..SessionContext::default()
        };
        let mut saved = Vec::new();
        for assembled in [false, true] {
            let registry = if assembled {
                Arc::new(registry_with_config(state.path()).await.registry)
            } else {
                // The production constructor's registry, built without its
                // process-env model/credential read (`build_state_from_env`).
                Arc::new(CapabilityRegistry::new(vec![Arc::new(
                    BuiltinProvider::with_artifact_state(state.path()),
                )]))
            };
            let read = registry
                .tools_for_session(&ctx)
                .await
                .into_iter()
                .find(|tool| tool.name() == "read")
                .unwrap();
            let plain_ctx = SessionContext {
                artifacts: false,
                ..ctx.clone()
            };
            let plain = registry
                .tools_for_session(&plain_ctx)
                .await
                .into_iter()
                .find(|tool| tool.name() == "read")
                .unwrap();
            let expected = plain
                .execute("plain", serde_json::json!({"path": source}))
                .await
                .unwrap();
            let expected = expected.content[0].as_text().unwrap().as_bytes().to_vec();
            let result = read
                .execute("spill", serde_json::json!({"path": source}))
                .await
                .unwrap();
            let shown = result.content[0].as_text().unwrap();
            let id = shown
                .rsplit_once("read artifact://")
                .unwrap()
                .1
                .trim_end_matches(']');
            saved.push((format!("artifact://{id}"), expected));
        } // All registries and tools destroyed before reopening.

        let registry = registry_with_config(state.path()).await.registry;
        let read = registry
            .tools_for_session(&ctx)
            .await
            .into_iter()
            .find(|tool| tool.name() == "read")
            .unwrap();
        for (path, expected) in saved {
            let mut recovered = Vec::new();
            while recovered.len() < expected.len() {
                let result = read
                    .execute(
                        "recover",
                        serde_json::json!({
                            "path": path, "byte_offset": recovered.len(), "byte_limit": 4096
                        }),
                    )
                    .await
                    .unwrap();
                let shown = result.content[0].as_text().unwrap();
                assert!(shown.len() < 32 * 1024);
                let (_, payload) = shown.split_once('\n').unwrap();
                let payload = payload
                    .rsplit_once("[continue with byte_offset=")
                    .map_or(payload, |(body, _)| body);
                assert!(!payload.is_empty());
                recovered.extend_from_slice(payload.as_bytes());
            }
            assert_eq!(recovered, expected);
            let other = SessionContext {
                session_id: Some("foreign-fixture".into()),
                ..ctx.clone()
            };
            let foreign_read = registry
                .tools_for_session(&other)
                .await
                .into_iter()
                .find(|tool| tool.name() == "read")
                .unwrap();
            assert_eq!(
                foreign_read
                    .execute("foreign", serde_json::json!({"path": path}))
                    .await
                    .unwrap_err(),
                format!("artifact not found: {path}")
            );
        }
    }

    #[tokio::test]
    async fn runtime_wires_the_browser_from_ocean_toml_and_exposes_lifecycle_hooks() {
        let dir = std::env::temp_dir().join(format!("ocean-browser-rt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // Hermetic stand-in for `AgentRuntime::with_config_dir`, which resolves
        // the model from the real process env and refuses to start without one.
        let boot_runtime = || {
            runtime_with_env(
                dir.clone(),
                provider_config(ProviderId::Fake, "fake-ok", false),
                Some(provider_env(&[])),
            )
        };

        // No ocean.toml: built-in defaults, and the hooks work with no sessions.
        let runtime = boot_runtime().with_extensions(None).await;
        assert!(runtime.browser().is_some());
        assert_eq!(runtime.browser_idle_secs(), 900);
        assert!(!runtime.close_browser_session("none").await);
        assert_eq!(runtime.reap_idle_browsers().await, 0);
        assert_eq!(runtime.browser_session_profile_dir("none").await, None);
        assert_eq!(runtime.active_browser_session().await, None);
        runtime.shutdown_browsers().await;

        // `[browser]` in ocean.toml reaches the runtime.
        std::fs::write(
            dir.join("ocean.toml"),
            "[browser]\nlocal_mode = \"per_session\"\nmax_sessions = 2\nidle_secs = 60\n",
        )
        .unwrap();
        let runtime = boot_runtime().with_extensions(None).await;
        assert_eq!(runtime.browser_idle_secs(), 60);
        assert!(!runtime.browser().expect("browser provider").is_shared());

        // A `[browser]` that cannot be used is not replaced by the default one.
        std::fs::write(dir.join("ocean.toml"), "[browser]\nmax_sessions = 0\n").unwrap();
        let runtime = boot_runtime().with_extensions(None).await;
        assert!(runtime.browser().is_none());
        assert_eq!(runtime.settings().problems[0].section, "browser");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn browser_backend_follows_the_browser_section() {
        let local =
            std::env::temp_dir().join(format!("ocean-browser-local-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&local).unwrap();
        let built = registry_with_config(&local).await;
        let default_cfg = browser_provider_config(&local, &config::BrowserSection::default());
        assert_eq!(
            default_cfg.shared_profile,
            Some(local.join("chrome-profile")),
            "the default is the shared browser on the persistent profile"
        );
        assert!(default_cfg.is_shared());
        let per_session = browser_provider_config(
            &local,
            &config::BrowserSection {
                local_mode: config::BrowserLocalMode::PerSession,
                release_after_turn_secs: 45,
                ..Default::default()
            },
        );
        assert!(!per_session.is_shared() && per_session.shared_profile.is_none());
        assert_eq!(per_session.release_after_turn_secs, 45);
        assert_eq!(default_cfg.release_after_turn_secs, 300);
        let remote_cfg = browser_provider_config(
            &local,
            &config::BrowserSection {
                backend: config::BrowserBackend::Remote,
                pool_url: Some("http://pool.test:7790".into()),
                ..Default::default()
            },
        );
        assert!(
            !remote_cfg.is_shared() && remote_cfg.shared_profile.is_none(),
            "remote is per session whatever local_mode says"
        );

        let browser = built.browser.expect("browser provider is kept");
        assert!(browser.remote_pool().is_none(), "local is the default");
        assert!(browser.boxes().is_empty());
        assert!(built
            .registry
            .providers()
            .iter()
            .any(|p| p.id() == "browser"));

        let remote =
            std::env::temp_dir().join(format!("ocean-browser-remote-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::write(
            remote.join("ocean.toml"),
            "[browser]\nbackend = \"remote\"\npool_url = \"http://pool.test:7790\"\n",
        )
        .unwrap();
        let built = registry_with_config(&remote).await;
        let browser = built.browser.expect("browser provider is kept");
        assert!(browser.remote_pool().is_some(), "remote backend is wired");
        // Nothing is leased until a browser tool runs.
        assert!(browser.boxes().is_empty());
        assert!(!browser.close_session("no-such-session").await);

        let _ = std::fs::remove_dir_all(local);
        let _ = std::fs::remove_dir_all(remote);
    }

    // An enabled `[offshore]` table registers the offshore provider and its ten
    // tools alongside the built-ins.
    #[tokio::test]
    async fn offshore_provider_registered_when_configured() {
        let config_dir = temp_config_dir("offshore-enabled");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("ocean.toml"),
            r#"
            [offshore]
            remote_url = "http://100.90.205.60:4780"
            ssh_host = "smathdaddy@100.90.205.60"
            "#,
        )
        .unwrap();

        let registry = registry_with_config(&config_dir).await.registry;
        assert!(
            registry.providers().iter().any(|p| p.id() == "offshore"),
            "offshore provider registered"
        );
        let tools = registry.tools_for_session(&SessionContext::default()).await;
        let offshore: Vec<_> = tools
            .iter()
            .filter(|t| t.name().starts_with("offshore_"))
            .collect();
        assert_eq!(offshore.len(), 10, "the full offshore family is offered");
        assert!(
            tools.iter().any(|t| t.name() == "offshore_dispatch"),
            "dispatch present"
        );
        assert!(
            tools.iter().any(|t| t.name() == "bash"),
            "built-ins still present"
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    // No `[offshore]` table — or a disabled one — registers nothing: zero
    // behavior change for unconfigured daemons.
    #[tokio::test]
    async fn offshore_provider_absent_without_config_or_when_disabled() {
        let no_table = temp_config_dir("offshore-absent");
        std::fs::create_dir_all(&no_table).unwrap();
        let registry = registry_with_config(&no_table).await.registry;
        assert!(
            !registry.providers().iter().any(|p| p.id() == "offshore"),
            "no table → no offshore provider"
        );
        let _ = std::fs::remove_dir_all(no_table);

        let disabled = temp_config_dir("offshore-disabled");
        std::fs::create_dir_all(&disabled).unwrap();
        std::fs::write(
            disabled.join("ocean.toml"),
            r#"
            [offshore]
            remote_url = "http://100.90.205.60:4780"
            ssh_host = "smathdaddy@100.90.205.60"
            enabled = false
            "#,
        )
        .unwrap();
        let registry = registry_with_config(&disabled).await.registry;
        assert!(
            !registry.providers().iter().any(|p| p.id() == "offshore"),
            "enabled = false → no offshore provider"
        );
        let _ = std::fs::remove_dir_all(disabled);
    }

    // A plugin whose manifest can't parse is skipped, never breaking discovery
    // of the valid plugin beside it.
    #[tokio::test]
    async fn bad_manifest_is_skipped_not_fatal() {
        let config_dir = temp_config_dir("plugin-bad-manifest");
        let plugins = config_dir.join(PLUGINS_DIRNAME);

        // A broken plugin: manifest is not valid TOML / missing required fields.
        let broken = plugins.join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("plugin.toml"), "this is not = valid [ toml").unwrap();

        // A good plugin alongside it.
        let good = plugins.join("echo-pack");
        std::fs::create_dir_all(&good).unwrap();
        let script = write_echo_plugin_script(&good);
        let manifest = format!(
            "name = \"echo-pack\"\nversion = \"0.1.0\"\nentry = \"{}\"\n\n[[tool]]\nname = \"echo\"\n",
            script.file_name().unwrap().to_string_lossy()
        );
        std::fs::write(good.join("plugin.toml"), manifest).unwrap();

        let providers = discover_plugin_providers(&config_dir, &OwnedPlugins::default()).await;
        assert_eq!(providers.len(), 1, "broken plugin skipped, good one loaded");

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn cap_session_history_keeps_accepted_user_checkpoint_aligned() {
        let (rt, _) = compact_runtime("cap-accepted-checkpoint", vec![]);
        let mut messages: Vec<_> = (0..MAX_SESSION_MESSAGES)
            .map(|_| Message::user_text("repeated ask"))
            .collect();
        let (id, _) = seeded_session(&rt, messages.clone());
        let mut stored = session::load(&rt.config_dir, id).unwrap();
        AgentRuntime::mark_turn_started(
            &mut stored,
            RequestId::new_v4(),
            "latest ask",
            None,
            None,
            false,
            None,
            None,
        );
        let boundary = Some(messages.len());
        for extra in 1..=MAX_SESSION_MESSAGES {
            messages.push(Message::Assistant(scripted_assistant("reply")));
            replace_capped_session_history(&mut stored, messages.clone(), boundary);
            session::save(&rt.config_dir, &stored).unwrap();
            let detail = rt.session_detail(id).unwrap();
            let expected = MAX_SESSION_MESSAGES - extra;
            assert_eq!(
                detail.durable_turn.unwrap().accepted_user_boundary,
                (expected > 0).then_some(expected)
            );
            if expected > 0 {
                assert_eq!(detail.transcript[expected - 1].role, "user");
            }
        }
        let _ = std::fs::remove_dir_all(&rt.config_dir);
    }

    #[test]
    fn cap_session_history_keeps_most_recent_within_limit() {
        let msgs: Vec<Message> = (0..MAX_SESSION_MESSAGES + 50)
            .map(|i| Message::user_text(format!("m{i}")))
            .collect();
        let capped = cap_session_history(msgs);
        assert!(capped.len() <= MAX_SESSION_MESSAGES);
        // Oldest dropped, newest retained.
        assert!(matches!(
            capped.last(),
            Some(Message::Assistant(_)) | Some(Message::User { .. })
        ));
        if let Some(Message::User { content, .. }) = capped.last() {
            let want = format!("m{}", MAX_SESSION_MESSAGES + 50 - 1);
            assert!(content.iter().any(|c| c.as_text() == Some(want.as_str())));
        }
    }

    #[test]
    fn cap_session_history_drops_leading_orphan_tool_results() {
        use ocean_protocol::ToolResultMessage;
        // Build an over-limit history where the trim boundary lands on a
        // tool-result; the kept slice must not begin with one.
        let mut msgs: Vec<Message> = Vec::new();
        for _ in 0..MAX_SESSION_MESSAGES + 5 {
            msgs.push(Message::user_text("u"));
        }
        // Force the message right after the drop boundary to be a tool result.
        let boundary = msgs.len() - MAX_SESSION_MESSAGES;
        msgs[boundary] = Message::ToolResult(ToolResultMessage {
            tool_call_id: "c".into(),
            tool_name: "bash".into(),
            content: vec![Content::text("orphan")],
            is_error: false,
            timestamp: 0,
        });
        let capped = cap_session_history(msgs);
        assert!(!matches!(capped.first(), Some(Message::ToolResult(_))));
    }

    // OCEAN-85: the orphan-trim drops a *run* of leading tool-results, not just
    // one. If a turn ended mid-tool-call and the trim boundary lands inside a
    // back-to-back batch of tool-results whose originating ToolCall was dropped,
    // every one of them is an orphan a provider would reject on replay — the
    // `while` loop must peel them all.
    #[test]
    fn cap_session_history_drops_a_run_of_leading_orphan_tool_results() {
        use ocean_protocol::ToolResultMessage;
        let orphan = |id: &str| {
            Message::ToolResult(ToolResultMessage {
                tool_call_id: id.into(),
                tool_name: "bash".into(),
                content: vec![Content::text("orphan")],
                is_error: false,
                timestamp: 0,
            })
        };

        let mut msgs: Vec<Message> = Vec::new();
        for _ in 0..MAX_SESSION_MESSAGES + 6 {
            msgs.push(Message::user_text("u"));
        }
        // Three consecutive tool-results straddling the boundary, then real
        // content. After trimming to MAX, the kept head begins with the run.
        let boundary = msgs.len() - MAX_SESSION_MESSAGES;
        msgs[boundary] = orphan("c1");
        msgs[boundary + 1] = orphan("c2");
        msgs[boundary + 2] = orphan("c3");

        let capped = cap_session_history(msgs);
        // The whole run is peeled — the head is NOT a tool-result...
        assert!(
            !matches!(capped.first(), Some(Message::ToolResult(_))),
            "leading orphan run not fully dropped"
        );
        // ...and no orphan tool-result remains as the very first message.
        assert!(matches!(capped.first(), Some(Message::User { .. })));
    }

    // OCEAN-85: trimming must not over-drop. A clean conversation that lands
    // exactly on the cap, or just over it with no orphan at the boundary, keeps
    // a non-tool-result head and stays within the bound.
    #[test]
    fn cap_session_history_keeps_clean_head_when_boundary_is_not_an_orphan() {
        use ocean_protocol::{AssistantMessage, StopReason, Usage};
        let assistant = || {
            Message::Assistant(AssistantMessage {
                content: vec![Content::text("ok")],
                api: "fake".into(),
                provider: "fake".into(),
                model: "fake-ok".into(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 0,
            })
        };
        // Alternating user/assistant, a few over the cap. No tool-results at all,
        // so the boundary message is a normal turn — nothing should be peeled
        // beyond the plain drain.
        let mut msgs: Vec<Message> = Vec::new();
        for i in 0..MAX_SESSION_MESSAGES + 8 {
            if i % 2 == 0 {
                msgs.push(Message::user_text(format!("u{i}")));
            } else {
                msgs.push(assistant());
            }
        }
        let capped = cap_session_history(msgs);
        assert_eq!(
            capped.len(),
            MAX_SESSION_MESSAGES,
            "clean history should trim to exactly the cap, no over-drop"
        );
        assert!(
            !matches!(capped.first(), Some(Message::ToolResult(_))),
            "clean head must not be a tool-result"
        );
    }

    #[test]
    fn hub_route_keeps_upstream_api_and_login_identity() {
        let mut config = provider_config(ProviderId::ClaudeCode, "claude-code-sonnet-5-5", true);
        config.selection.base_url = "https://api.anthropic.com".into();
        config.hub = Some(ocean_providers::HubRoute {
            base_url: "http://hub.test:4780".into(),
        });
        let state = state_from_provider_config(config).unwrap();
        assert_eq!(state.model.api, "ocean-hub");
        assert_eq!(state.model.base_url, "http://hub.test:4780");
        assert_eq!(state.model.provider, "claude-code");
        assert_eq!(state.model.id, "claude-sonnet-5-5");
        assert_eq!(
            state.hub_upstream_api.as_deref(),
            Some("anthropic-messages")
        );
        assert_eq!(
            state.provider_config.selection.base_url,
            "https://api.anthropic.com"
        );
    }

    fn provider_config(provider: ProviderId, model: &str, credential: bool) -> ProviderConfig {
        ProviderConfig {
            hub: None,
            selection: ocean_providers::ModelSelection {
                provider,
                model: model.to_string(),
                base_url: "fake://local".to_string(),
                context_window: 1_000,
                max_output_tokens: 1_000,
            },
            credential: credential.then(|| ocean_providers::ResolvedCredential {
                secret: ocean_providers::SecretString::new("test-secret").unwrap(),
                source: ocean_providers::CredentialSource::Env {
                    name: "OCEAN_TEST_API_KEY".into(),
                },
                kind: ocean_providers::CredentialKind::ApiKey,
            }),
            account_id: None,
        }
    }

    /// A claude-code OAuth block at `path`, expiring `expires_in_secs` from
    /// now (negative = already expired).
    fn write_claude_code_auth(path: &std::path::Path, access: &str, expires_in_secs: i64) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let expires_ms = (now + expires_in_secs) * 1_000;
        std::fs::write(
            path,
            format!(
                r#"{{"claude-code":{{"type":"oauth","access":"{access}","refresh":"r","expires":{expires_ms}}}}}"#
            ),
        )
        .unwrap();
    }

    /// A runtime whose stored snapshot was resolved from `env` for
    /// `claude-sonnet-5` — i.e. exactly what `set_model` would have stored
    /// given the auth file as it was at selection time.
    fn claude_runtime_resolved_from(env: &ProviderEnv, dir: PathBuf) -> AgentRuntime {
        let mut probe = env.clone();
        probe
            .vars
            .insert("OCEAN_MODEL".to_string(), "claude-sonnet-5".to_string());
        let stored = resolve_provider_config(&probe).unwrap();
        runtime_with_env(dir, stored, Some(env.clone()))
    }

    fn resnapshot_env(name: &str) -> (PathBuf, ProviderEnv) {
        let dir = std::env::temp_dir().join(format!(
            "ocean-agent-resnapshot-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let env = ProviderEnv {
            vars: std::collections::BTreeMap::new(),
            auth_file: Some(dir.join("auth.json")),
            codex_auth_file: None,
        };
        (dir, env)
    }

    #[test]
    fn global_snapshot_picks_up_a_credential_refreshed_after_selection() {
        // The daemon (re)started while the claude-code block was expired, so
        // the stored snapshot has NO credential. The turn-top refresh then
        // rewrote auth.json with a live token. The turn must see that token —
        // and so must `/ready` afterwards — without anyone re-picking the model.
        let (dir, env) = resnapshot_env("expired-at-select");
        let auth = env.auth_file.clone().unwrap();
        write_claude_code_auth(&auth, "expired-bearer", -60);
        let rt = claude_runtime_resolved_from(&env, dir.clone());
        assert!(
            !rt.provider_readiness().ok,
            "stored snapshot starts degraded"
        );
        assert_eq!(rt.snapshot().api_key, None);

        write_claude_code_auth(&auth, "fresh-bearer", 3_600);
        let state = rt.refreshed_global_snapshot(&env);
        assert_eq!(state.api_key.as_deref(), Some("fresh-bearer"));
        assert_eq!(state.provider_config.selection.model, "claude-sonnet-5");
        assert!(rt.provider_readiness().ok, "written back: /ready agrees");
        assert_eq!(rt.snapshot().api_key.as_deref(), Some("fresh-bearer"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn global_snapshot_follows_a_token_rotated_after_selection() {
        // Ready at selection, then the refresh rotated the bearer on disk. The
        // stream must send the new one, not the token captured at selection.
        let (dir, env) = resnapshot_env("rotated");
        let auth = env.auth_file.clone().unwrap();
        write_claude_code_auth(&auth, "old-bearer", 3_600);
        let rt = claude_runtime_resolved_from(&env, dir.clone());
        assert_eq!(rt.snapshot().api_key.as_deref(), Some("old-bearer"));

        write_claude_code_auth(&auth, "new-bearer", 3_600);
        assert_eq!(
            rt.refreshed_global_snapshot(&env).api_key.as_deref(),
            Some("new-bearer")
        );
        assert_eq!(rt.snapshot().api_key.as_deref(), Some("new-bearer"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn global_snapshot_keeps_the_stored_credential_when_none_resolves() {
        // The auth file vanished (or the block did) after selection. Nothing on
        // disk is better than what the snapshot holds, so the turn keeps the
        // stored credential exactly as before this re-resolution existed.
        let (dir, env) = resnapshot_env("vanished");
        let auth = env.auth_file.clone().unwrap();
        write_claude_code_auth(&auth, "stored-bearer", 3_600);
        let rt = claude_runtime_resolved_from(&env, dir.clone());

        std::fs::remove_file(&auth).unwrap();
        assert_eq!(
            rt.refreshed_global_snapshot(&env).api_key.as_deref(),
            Some("stored-bearer")
        );
        assert_eq!(rt.snapshot().api_key.as_deref(), Some("stored-bearer"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn steering_reaches_only_the_session_with_an_open_turn() {
        let rt = runtime(
            temp_config_dir("steering-registry"),
            provider_config(ProviderId::OpenAi, "test-model", true),
        );
        let busy = SessionId::new_v4();
        let idle = SessionId::new_v4();
        let turn = RequestId::new_v4();
        let msg = |id: &str| ocean_runtime::SteeringMessage {
            id: id.into(),
            text: "note".into(),
        };

        assert_eq!(
            rt.steer(busy, Some(turn), msg("before")),
            Err(ocean_runtime::SteerRefusal::Closed),
            "no turn registered yet"
        );
        let registration = rt.open_steering(busy, turn);
        let inbox = registration.inbox();
        assert_eq!(rt.steer(busy, Some(turn), msg("during")), Ok(turn));
        assert_eq!(
            rt.steer(idle, Some(turn), msg("elsewhere")),
            Err(ocean_runtime::SteerRefusal::Closed),
            "another session's turn is not this one"
        );
        assert_eq!(inbox.take_pending().len(), 1);

        drop(registration);
        assert!(inbox.is_closed(), "ending the turn closes its inbox");
        assert_eq!(
            rt.steer(busy, Some(turn), msg("after")),
            Err(ocean_runtime::SteerRefusal::Closed),
            "a finished turn refuses steering"
        );
    }

    #[test]
    fn steering_stale_registration_never_unregisters_or_enqueues_on_a_replacement() {
        let rt = runtime(
            temp_config_dir("steering-registry"),
            provider_config(ProviderId::OpenAi, "test-model", true),
        );
        let sid = SessionId::new_v4();
        let old_turn = RequestId::new_v4();
        let new_turn = RequestId::new_v4();
        let msg = |id: &str| ocean_runtime::SteeringMessage {
            id: id.into(),
            text: "note".into(),
        };
        let old = rt.open_steering(sid, old_turn);
        let old_inbox = old.inbox();
        let new = rt.open_steering(sid, new_turn);
        assert!(old_inbox.is_closed(), "replacing a stale inbox closes it");
        drop(old);
        assert_eq!(
            rt.steer(sid, Some(old_turn), msg("stale")),
            Err(ocean_runtime::SteerRefusal::Closed)
        );
        assert!(new.inbox().take_pending().is_empty());
        assert_eq!(
            rt.steer(sid, None, msg("legacy")),
            Ok(new_turn),
            "the old registration's drop must leave the new turn registered"
        );
        drop(new);
    }

    fn runtime(config_dir: PathBuf, provider_config: ProviderConfig) -> AgentRuntime {
        runtime_with_env(config_dir, provider_config, Some(provider_env(&[])))
    }

    /// Like [`runtime`] but injects a deterministic [`ProviderEnv`] used by the
    /// failover decision (OCEAN-275), so `prompt`-level failover can be tested
    /// without touching the global process environment. `None` ⇒ falls back to
    /// the real process env (same as production).
    fn runtime_with_env(
        config_dir: PathBuf,
        provider_config: ProviderConfig,
        test_env: Option<ProviderEnv>,
    ) -> AgentRuntime {
        let state = state_from_provider_config(provider_config).unwrap();
        let settings = Arc::new(Settings::load(&config_dir));
        AgentRuntime {
            session_index: Arc::new(session::SessionIndex::new(&config_dir)),
            turn_hooks: TurnHooks::new(config_dir.clone(), &settings),
            config_dir,
            state: std::sync::Arc::new(std::sync::RwLock::new(state)),
            capabilities: Arc::new(CapabilityRegistry::builtin_only()),
            owned_plugins: Arc::new(OwnedPlugins::default()),
            browser: None,
            memory_factory: None,
            startup_native_mcp: Default::default(),
            session_locks: Arc::new(std::sync::Mutex::new(HashMap::new())),
            steering: SteeringRegistry::default(),
            settings,
            provider_quarantine: Arc::new(ProviderRefusalQuarantine::default()),
            test_env,
            test_compact_provider: None,
            test_turn_provider: None,
            test_dispatch_status: HashMap::new(),
            test_dispatch_attempts: Arc::new(std::sync::Mutex::new(Vec::new())),
            test_provider_now: None,
        }
    }

    #[test]
    fn current_openai_api_models_use_responses_and_preserve_reasoning() {
        for id in [
            "gpt-6.1-sol",
            "gpt-6-astra",
            "gpt-6-sol",
            "gpt-6-luna",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
        ] {
            let config = provider_config(ProviderId::OpenAi, id, true);
            let model = model_from_provider_config(&config).unwrap();
            assert_eq!(model.api, "openai-responses");
            assert_eq!(model.provider, "openai");
            assert_eq!(model.id, id);
            assert_eq!(model.base_url, config.selection.base_url);
            assert!(model.supports_images);
            assert!(!should_strip_assistant_thinking(&ProviderId::OpenAi, id));
            assert!(should_strip_assistant_thinking(
                &ProviderId::OpenAiCompatible,
                id
            ));
        }
        assert!(should_strip_assistant_thinking(
            &ProviderId::OpenAi,
            "gpt-4o"
        ));
        assert_eq!(
            model_from_provider_config(&provider_config(ProviderId::OpenAi, "gpt-4o", true))
                .unwrap()
                .api,
            "openai-completions"
        );
    }

    #[test]
    fn glm_provider_config_maps_to_openai_compat_model() {
        // GLM (Zhipu) is an OpenAI-compatible chat-completions endpoint: the
        // resolved Model must carry provider "glm", the openai-completions api,
        // the selected model id, and preserve the selection's base URL and
        // token limits verbatim.
        let config = provider_config(ProviderId::Glm, "glm-4.6", true);
        let model = model_from_provider_config(&config).expect("glm model resolves");

        assert_eq!(model.provider, "glm");
        assert_eq!(model.api, "openai-completions");
        assert_eq!(model.id, "glm-4.6");
        assert_eq!(model.base_url, "fake://local");
        assert_eq!(model.context_window, 1_000);
        assert_eq!(model.max_tokens, 1_000);
    }

    #[test]
    fn glm_5_3_flash_enables_multimodal_input_only_for_the_flash_route() {
        let flash = provider_config(ProviderId::Glm, "glm-5.3-flash", true);
        let flash_model = model_from_provider_config(&flash).expect("glm flash resolves");
        assert!(flash_model.supports_images);

        let text_only = provider_config(ProviderId::Glm, "glm-5.3", true);
        let text_model = model_from_provider_config(&text_only).expect("glm 5.3 resolves");
        assert!(!text_model.supports_images);
    }

    #[test]
    fn claude_fable_5_1_maps_to_current_anthropic_model() {
        let config = provider_config(ProviderId::ClaudeCode, "claude-fable-5-1", true);
        let model = model_from_provider_config(&config).expect("fable 5.1 resolves");
        assert_eq!(model.provider, "anthropic");
        assert_eq!(model.api, "anthropic-messages");
        assert_eq!(model.id, "claude-fable-5-1");
        assert_eq!(model.context_window, 1_000_000);
        assert_eq!(model.max_tokens, 128_000);
    }

    /// Explicit operator diagnostic for the Anthropic thinking-binding check:
    /// two requests to one exact model id (`OCEAN_MODEL_PROBE_IDS`), the second
    /// replaying the first's thinking block under a changed system prompt.
    /// The request must complete either way: cleanly on an account the check
    /// is not enforced on, or through the adapter's recovery on one it is (the
    /// 400, the retry with the block dropped, and the API's `thinking_dropped`
    /// report in the warn log). The probe prints which, so it also tells an
    /// operator whether the account is enforced. Fixed prompts, no tools, no
    /// session, no store, no credential refresh.
    #[tokio::test]
    #[ignore = "requires OCEAN_LIVE_MODEL_PROBE=1, OCEAN_MODEL_PROBE_IDS=<one id> and a configured account"]
    async fn live_edited_history_still_completes_with_replayed_thinking() {
        use futures::StreamExt;
        use std::io::Write;
        assert_eq!(std::env::var("OCEAN_LIVE_MODEL_PROBE").as_deref(), Ok("1"));
        // The adapter reports what the API did to the request in its log.
        // Keep a copy to assert on, and echo it to the probe's output.
        static LOG: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());
        struct Sink;
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if let Ok(mut log) = LOG.lock() {
                    log.extend_from_slice(bytes);
                }
                std::io::stdout().write_all(bytes)?;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                std::io::stdout().flush()
            }
        }
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("ocean_protocol=warn")),
            )
            .with_writer(|| Sink)
            .try_init();
        let id = std::env::var("OCEAN_MODEL_PROBE_IDS").expect("one exact model id");
        assert!(!id.contains(','), "probe one id at a time");
        let mut env = ProviderEnv::from_process();
        env.vars.remove("OCEAN_PROVIDER");
        if let Ok(provider) = std::env::var("OCEAN_MODEL_PROBE_PROVIDER") {
            env.vars.insert("OCEAN_PROVIDER".into(), provider);
        }
        env.vars.insert("OCEAN_MODEL".into(), id.clone());
        let config =
            ocean_providers::resolve_provider_config(&env).expect("catalog route resolves");
        assert!(config.readiness().ok, "{id}: no credential visible");
        let model = model_from_provider_config(&config).expect("catalog model constructs");
        let mut options = ocean_protocol::StreamOptions {
            api_key: config
                .credential
                .as_ref()
                .map(|credential| credential.secret.expose().to_owned()),
            base_url: Some(config.selection.base_url.clone()),
            auth: auth_method_for(&config),
            // High enough that adaptive thinking produces a block to replay.
            reasoning: Some(ocean_protocol::ThinkingLevel::Xhigh),
            max_tokens: Some(4096),
            ..Default::default()
        };
        if let Some(account_id) = &config.account_id {
            options
                .headers
                .insert("chatgpt-account-id".into(), account_id.clone());
        }
        async fn complete(
            model: &ocean_protocol::Model,
            context: &ocean_protocol::Context,
            options: &ocean_protocol::StreamOptions,
        ) -> Result<ocean_protocol::AssistantMessage, String> {
            let mut stream = ocean_protocol::stream_simple(model, context, options)
                .await
                .map_err(|error| error.to_string())?;
            while let Some(event) = stream.next().await {
                match event.map_err(|error| error.to_string())? {
                    ocean_protocol::AssistantMessageEvent::Done { message, .. } => {
                        return Ok(message)
                    }
                    ocean_protocol::AssistantMessageEvent::Error { error, .. } => {
                        return Err(error.error_message.unwrap_or_default())
                    }
                    _ => {}
                }
            }
            Err("missing completion".into())
        }
        let probe = async {
            let first = ocean_protocol::Context {
                system_prompt: Some("You are a terse assistant.".into()),
                messages: vec![Message::user_text(
                    "Reason through this privately and carefully before you answer; it has a \
                     trap. Five people sit in a row of five seats numbered 1 to 5. Ada is not \
                     at either end. Bo sits immediately left of Cy. Di is in seat 5. Ev is \
                     somewhere left of Ada. Cy is not next to Di. Reply with only the seating \
                     order from seat 1 to seat 5, names separated by commas.",
                )],
                ..Default::default()
            };
            let answer = complete(&model, &first, &options).await?;
            for content in &answer.content {
                let shape = match content {
                    Content::Thinking {
                        thinking,
                        thinking_signature,
                    } => format!(
                        "thinking text={} signature={}",
                        thinking.chars().count(),
                        thinking_signature.as_ref().map_or(0, |s| s.len())
                    ),
                    Content::Text { text } => format!("text={}", text.chars().count()),
                    other => format!("{other:?}").chars().take(40).collect(),
                };
                println!("BINDING_PROBE first reply block: {shape}");
            }
            let replayed_thinking = answer.content.iter().any(|content| {
                matches!(
                    content,
                    Content::Thinking {
                        thinking_signature: Some(signature),
                        ..
                    } if !signature.is_empty()
                )
            });
            // The system prompt changes between the requests, as it does
            // between two turns when a commit was made.
            let edited = ocean_protocol::Context {
                system_prompt: Some("You are a terse assistant. Reply in uppercase words.".into()),
                messages: vec![
                    first.messages[0].clone(),
                    Message::Assistant(answer),
                    Message::user_text("Now swap Bo and Cy's constraint direction: Bo sits immediately right of Cy. Only the order."),
                ],
                ..Default::default()
            };
            let second = complete(&model, &edited, &options).await?;
            let text: String = second
                .content
                .iter()
                .filter_map(|content| content.as_text())
                .collect();
            Ok::<_, String>((replayed_thinking, text, second.usage.total_tokens))
        };
        match tokio::time::timeout(std::time::Duration::from_secs(120), probe).await {
            Ok(Ok((replayed_thinking, text, tokens))) => {
                assert!(
                    replayed_thinking,
                    "the first reply carried no signed thinking block, so nothing was replayed; rerun"
                );
                let log = LOG
                    .lock()
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default();
                let recovered = log.contains("retrying with the block dropped");
                let reported = log.contains("thinking_dropped");
                println!(
                    "BINDING_PROBE {} {} completed account={} tokens={tokens} reply={:?}",
                    config.selection.provider.as_str(),
                    id,
                    if recovered {
                        "enforced"
                    } else {
                        "not_enforced"
                    },
                    text.trim()
                );
                assert!(
                    !recovered || reported,
                    "the retry completed but the API did not report the dropped block; log:\n{log}"
                );
            }
            Ok(Err(error)) => panic!("BINDING_PROBE {id} failed: {error}"),
            Err(_) => panic!("BINDING_PROBE {id} timed out"),
        }
    }

    /// Explicit operator diagnostic: fixed prompt, no tools/session/store/refresh.
    /// Ordinary tests never read credentials or contact a provider.
    #[tokio::test]
    #[ignore = "requires OCEAN_LIVE_MODEL_PROBE=1 and configured provider accounts"]
    async fn live_catalog_models_complete_tool_free_prompt() {
        use futures::StreamExt;
        assert_eq!(std::env::var("OCEAN_LIVE_MODEL_PROBE").as_deref(), Ok("1"));
        fn error_status(error: &ocean_protocol::Error) -> String {
            use ocean_protocol::Error;
            match error {
                Error::ProviderError { status, body } => {
                    // Only fixed classes leave this scope; upstream bodies may
                    // echo private data or contain attacker-controlled text.
                    let text: String = body
                        .chars()
                        .take(4096)
                        .collect::<String>()
                        .to_ascii_lowercase();
                    let class = if text.contains("version") {
                        "version_gate"
                    } else if text.contains("model_not_found")
                        || text.contains("unsupported_model")
                        || (text.contains("model")
                            && (text.contains("not supported")
                                || text.contains("not available")
                                || text.contains("does not exist")))
                    {
                        "model_unavailable"
                    } else if text.contains("unsupported_parameter") {
                        "unsupported_parameter"
                    } else if text.contains("insufficient_quota") {
                        "quota"
                    } else if text.contains("max_output_tokens") {
                        "output_cap"
                    } else if text.contains("instructions") {
                        "instructions"
                    } else {
                        "rejected"
                    };
                    format!("http_{status}_{class}")
                }
                Error::RetryExhausted { source, .. } => error_status(source),
                Error::Http(_) | Error::StreamDropped(_) => "transport".into(),
                Error::MissingApiKey(_) => "missing_credential".into(),
                Error::Cancelled => "cancelled".into(),
                Error::UnsupportedProvider(_) => "unsupported_route".into(),
                Error::InvalidResponse(body) => {
                    let text: String = body
                        .chars()
                        .take(4096)
                        .collect::<String>()
                        .to_ascii_lowercase();
                    if text.contains("quota") || text.contains("billing") {
                        "stream_quota".into()
                    } else if text.contains("model_not_found") || text.contains("unsupported_model")
                    {
                        "stream_model_unavailable".into()
                    } else if text.contains("rate_limit") || text.contains("rate limit") {
                        "stream_rate_limit".into()
                    } else if text.contains("api key")
                        || text.contains("authentication")
                        || text.contains("unauthor")
                    {
                        "stream_auth_refused".into()
                    } else if [
                        "max_output_tokens",
                        "reasoning",
                        "summary",
                        "unsupported",
                        "instructions",
                    ]
                    .iter()
                    .any(|word| text.contains(word))
                    {
                        "stream_unsupported_parameter".into()
                    } else if text.contains("sse:") {
                        "invalid_sse".into()
                    } else {
                        "invalid_response".into()
                    }
                }
                _ => "protocol".into(),
            }
        }
        let mut env = ProviderEnv::from_process();
        env.vars.remove("OCEAN_PROVIDER");
        let filter = std::env::var("OCEAN_MODEL_PROBE_IDS").ok();
        if let Ok(provider) = std::env::var("OCEAN_MODEL_PROBE_PROVIDER") {
            assert!(
                filter.is_some(),
                "explicit provider probe requires exact model ids"
            );
            env.vars.insert("OCEAN_PROVIDER".into(), provider);
        }
        let mut failures = Vec::new();
        let mut passed = 0;
        let mut disconnected = 0;
        for known in ocean_providers::known_models() {
            if filter
                .as_ref()
                .is_some_and(|ids| !ids.split(',').any(|id| id.trim() == known.id))
            {
                continue;
            }
            env.vars.insert("OCEAN_MODEL".into(), known.id.clone());
            let config =
                ocean_providers::resolve_provider_config(&env).expect("catalog route resolves");
            if !config.readiness().ok {
                println!(
                    "MODEL_PROBE {} {} disconnected",
                    config.selection.provider.as_str(),
                    known.id
                );
                disconnected += 1;
                continue;
            }
            let model = model_from_provider_config(&config).expect("catalog model constructs");
            let mut options = ocean_protocol::StreamOptions {
                api_key: config
                    .credential
                    .as_ref()
                    .map(|credential| credential.secret.expose().to_owned()),
                base_url: Some(config.selection.base_url.clone()),
                auth: auth_method_for(&config),
                reasoning: Some(ocean_protocol::ThinkingLevel::Low),
                max_tokens: Some(1024),
                ..Default::default()
            };
            if let Some(account_id) = &config.account_id {
                options
                    .headers
                    .insert("chatgpt-account-id".into(), account_id.clone());
            }
            let context = ocean_protocol::Context {
                messages: vec![Message::user_text("Reply exactly OCEAN_MODEL_OK.")],
                ..Default::default()
            };
            let probe = async {
                let mut stream = ocean_protocol::stream_simple(&model, &context, &options)
                    .await
                    .map_err(|error| error_status(&error))?;
                while let Some(event) = stream.next().await {
                    match event.map_err(|error| error_status(&error))? {
                        ocean_protocol::AssistantMessageEvent::Done { message, .. } => {
                            let text: String = message
                                .content
                                .iter()
                                .filter_map(|content| content.as_text())
                                .collect();
                            if text.trim() == "OCEAN_MODEL_OK" {
                                return Ok(message.usage.total_tokens);
                            }
                            return Err("unexpected_output".to_owned());
                        }
                        ocean_protocol::AssistantMessageEvent::Error { .. } => {
                            return Err("stream_error".to_owned())
                        }
                        _ => {}
                    }
                }
                Err("missing_completion".to_owned())
            };
            let result = tokio::time::timeout(std::time::Duration::from_secs(45), probe).await;
            match result {
                Ok(Ok(tokens)) => {
                    passed += 1;
                    println!(
                        "MODEL_PROBE {} {} passed tokens={tokens}",
                        config.selection.provider.as_str(),
                        known.id
                    );
                }
                failed => {
                    let status = match failed {
                        Ok(Err(status)) => status,
                        _ => "timeout".into(),
                    };
                    println!(
                        "MODEL_PROBE {} {} {status}",
                        config.selection.provider.as_str(),
                        known.id
                    );
                    failures.push((known.id, status));
                }
            }
        }
        println!(
            "MODEL_PROBE_SUMMARY passed={passed} disconnected={disconnected} failed={}",
            failures.len()
        );
        assert!(passed > 0, "no configured route completed inference");
        assert!(
            failures.is_empty(),
            "configured routes failed: {failures:?}"
        );
    }

    #[test]
    fn every_auth_route_constructs_the_selected_runtime_model() {
        for route in ocean_providers::model_routes() {
            let env = ProviderEnv {
                vars: [
                    ("OCEAN_MODEL".into(), route.id.clone()),
                    ("OCEAN_PROVIDER".into(), "google".into()),
                ]
                .into(),
                auth_file: None,
                codex_auth_file: None,
            };
            let config = ocean_providers::resolve_provider_config(&env).unwrap();
            let model = model_from_provider_config(&config).unwrap();
            assert_eq!(model.id, route.model_id);
            assert_eq!(config.selection.provider.as_str(), route.provider);
            assert_eq!(model.context_window, config.selection.context_window);
            assert_eq!(model.max_tokens, config.selection.max_output_tokens);
            if route.provider == "openai" && ocean_providers::openai_uses_responses(&route.model_id)
            {
                assert_eq!(model.api, "openai-responses");
            }
        }
    }

    #[test]
    fn every_catalog_model_constructs_a_runtime_wire_model() {
        for known in ocean_providers::known_models() {
            // Selection-only resolution never reads auth or calls a provider.
            let env = ProviderEnv {
                vars: std::collections::BTreeMap::from([("OCEAN_MODEL".into(), known.id.clone())]),
                ..Default::default()
            };
            let selection = ocean_providers::resolve_model_selection(&env).unwrap();
            let config = ProviderConfig {
                hub: None,
                selection,
                credential: None,
                account_id: None,
            };
            let model = model_from_provider_config(&config)
                .unwrap_or_else(|error| panic!("{}: {error}", known.id));
            assert_eq!(model.id, known.id);
            assert_eq!(
                model.context_window, config.selection.context_window,
                "{}",
                known.id
            );
            assert_eq!(
                model.max_tokens, config.selection.max_output_tokens,
                "{}",
                known.id
            );
        }
    }

    #[test]
    fn claude_code_sonnet_alias_maps_to_anthropic_messages_model() {
        // Claude Code plan OAuth speaks the Anthropic Messages wire protocol;
        // the public picker alias must resolve to the real Anthropic model id
        // so ocean-agent never sends "claude-code-sonnet-4-6" on the wire.
        let config = provider_config(ProviderId::ClaudeCode, "claude-code-sonnet-4-6", true);
        let model = model_from_provider_config(&config).expect("claude-code sonnet alias resolves");

        assert_eq!(model.provider, "anthropic");
        assert_eq!(model.api, "anthropic-messages");
        assert_eq!(model.id, "claude-sonnet-4-6");
    }

    #[test]
    fn claude_code_opus_alias_maps_to_anthropic_messages_model() {
        let config = provider_config(ProviderId::ClaudeCode, "claude-code-opus-4-7", true);
        let model = model_from_provider_config(&config).expect("claude-code opus alias resolves");

        assert_eq!(model.provider, "anthropic");
        assert_eq!(model.api, "anthropic-messages");
        assert_eq!(model.id, "claude-opus-4-7");
    }

    #[test]
    fn claude_code_opus_5_alias_maps_to_real_anthropic_id() {
        // "claude-code-opus-5" is never sent on the wire — it must map to the
        // real Anthropic API id for the current Opus generation.
        let config = provider_config(ProviderId::ClaudeCode, "claude-code-opus-5", true);
        let model = model_from_provider_config(&config).expect("claude-code opus 5 resolves");
        assert_eq!(model.provider, "anthropic");
        assert_eq!(model.api, "anthropic-messages");
        assert_eq!(model.id, "claude-opus-5");

        // Legacy pinned sessions on Opus 4.8 still resolve.
        let legacy = provider_config(ProviderId::ClaudeCode, "claude-opus-4-8", true);
        let model = model_from_provider_config(&legacy).expect("legacy opus 4.8 resolves");
        assert_eq!(model.id, "claude-opus-4-8");
    }

    #[test]
    fn auth_method_follows_resolved_credential_kind() {
        use ocean_protocol::types::AuthMethod;

        // OAuth bearer credential (Codex / Claude Code) → Bearer.
        let bearer = ProviderConfig {
            hub: None,
            selection: ocean_providers::ModelSelection {
                provider: ProviderId::OpenAiCodex,
                model: "gpt-5.4".into(),
                base_url: "fake://local".into(),
                context_window: 1_000,
                max_output_tokens: 1_000,
            },
            credential: Some(ocean_providers::ResolvedCredential {
                secret: ocean_providers::SecretString::new("oauth-access-token").unwrap(),
                source: ocean_providers::CredentialSource::OceanAuthFile {
                    path: "auth.json".into(),
                },
                kind: ocean_providers::CredentialKind::OAuthBearer,
            }),
            account_id: None,
        };
        assert_eq!(auth_method_for(&bearer), AuthMethod::Bearer);

        // Regular env API-key credential → ApiKey (default wire shape).
        let api_key = provider_config(ProviderId::DeepSeek, "deepseek-chat", true);
        assert_eq!(auth_method_for(&api_key), AuthMethod::ApiKey);

        // No credential at all (keyless fake provider) → ApiKey default, never
        // Bearer: a missing token must not flip the wire convention.
        let none = provider_config(ProviderId::Fake, "fake-ok", false);
        assert_eq!(auth_method_for(&none), AuthMethod::ApiKey);
    }

    #[test]
    fn create_session_mints_empty_workspace_bound_session_without_a_prompt() {
        let config_dir = temp_config_dir("create-session");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );

        // No prompt is supplied — the container is created on its own.
        let (id, cwd, client_type) = runtime
            .create_session(".", Some("surface-web".into()))
            .unwrap();
        assert_eq!(cwd, ".");
        assert_eq!(client_type.as_deref(), Some("surface-web"));

        // It is persisted and resumable, with zero turns and the surface tagged.
        let detail = runtime.session_detail(id).unwrap();
        assert_eq!(detail.turns, 0);
        assert!(detail.resumable);
        assert_eq!(runtime.list_sessions(None).unwrap().len(), 1);

        // Each create mints a fresh id (matches the implicit create-on-turn path).
        // Omitting `client_type` tags the new session `"headless"` rather than `None`.
        let (id2, _, ct2) = runtime.create_session(".", None).unwrap();
        assert_ne!(id, id2);
        assert_eq!(ct2.as_deref(), Some("headless"));
        assert_eq!(
            runtime.session_detail(id2).unwrap().client_type.as_deref(),
            Some("headless")
        );
        // Blank `client_type` also falls back to `"headless"`, while `"factory"`
        // is preserved verbatim.
        let (id3, _, ct3) = runtime.create_session(".", Some("   ".into())).unwrap();
        assert_eq!(ct3.as_deref(), Some("headless"));
        assert_eq!(
            runtime.session_detail(id3).unwrap().client_type.as_deref(),
            Some("headless")
        );
        let (id4, _, ct4) = runtime.create_session(".", Some("factory".into())).unwrap();
        assert_eq!(ct4.as_deref(), Some("factory"));
        assert_eq!(
            runtime.session_detail(id4).unwrap().client_type.as_deref(),
            Some("factory")
        );
        assert_eq!(runtime.list_sessions(None).unwrap().len(), 4);

        // An empty cwd has nothing to bind to and is rejected.
        assert!(runtime.create_session("   ", None).is_err());

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn session_model_pin_resolution_prefers_durable_provenance_with_legacy_fallback() {
        let config = |config_revision| SessionModelConfig {
            model: "fake-ok".into(),
            provider: "fake".into(),
            config_revision,
            client_type: Some("test".into()),
            title: None,
            title_source: None,
            goal: None,
        };

        assert!(config(1).is_session_pinned("fake-ok"));
        assert!(!config(0).is_session_pinned("fake-ok"));
        assert!(config(0).is_session_pinned("fake-surface"));
        assert_eq!(config(1).model_spec(), "fake-ok");
    }

    #[test]
    fn session_model_spec_preserves_catalog_auth_route_for_turn_resolution() {
        for route in ocean_providers::model_routes() {
            let config = SessionModelConfig {
                model: route.model_id.clone(),
                provider: route.provider.clone(),
                config_revision: 1,
                client_type: None,
                title: None,
                title_source: None,
                goal: None,
            };
            assert_eq!(config.model_spec(), route.id);
            let selection = ocean_providers::resolve_model_selection(&ProviderEnv {
                vars: std::collections::BTreeMap::from([
                    ("OCEAN_MODEL".into(), config.model_spec()),
                    ("OCEAN_PROVIDER".into(), "google".into()),
                ]),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(selection.model, route.model_id);
            assert_eq!(selection.provider.as_str(), route.provider);
        }
    }

    #[tokio::test]
    async fn same_model_session_pin_persists_explicit_provenance() {
        let config_dir = temp_config_dir("same-model-session-pin");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        let (id, _, _) = runtime.create_session(".", Some("test".into())).unwrap();

        let inherited = runtime
            .session_model_config_optional(id)
            .unwrap()
            .expect("new session config");
        assert_eq!(inherited.config_revision, 0);
        assert!(!inherited.is_session_pinned("fake-ok"));

        runtime
            .set_session_model(id, "fake-ok".into(), "fake".into())
            .await
            .unwrap()
            .expect("session exists");
        let pinned = runtime
            .session_model_config_optional(id)
            .unwrap()
            .expect("persisted session config");
        assert_eq!(pinned.model, "fake-ok");
        assert_eq!(pinned.provider, "fake");
        assert_eq!(pinned.config_revision, 1);
        assert!(pinned.is_session_pinned("fake-ok"));

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn strips_assistant_thinking_for_openai_compatible_history_replay() {
        assert!(should_strip_assistant_thinking(
            &ProviderId::OpenAiCompatible,
            "example-reasoner"
        ));
        // DeepSeek wants the reasoning of earlier turns back.
        for model in ["deepseek-flash", "deepseek-v4-pro"] {
            assert!(!should_strip_assistant_thinking(
                &ProviderId::DeepSeek,
                model
            ));
        }

        let mut messages = vec![Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking {
                    thinking: "private chain of thought".into(),
                    thinking_signature: None,
                },
                Content::text("visible answer"),
            ],
            api: "chat".into(),
            provider: "openai-compatible".into(),
            model: "example-reasoner".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        })];

        strip_assistant_thinking_content(&mut messages);

        let Message::Assistant(assistant) = &messages[0] else {
            panic!("expected assistant message");
        };
        assert_eq!(assistant.content, vec![Content::text("visible answer")]);
    }

    #[test]
    fn history_shaping_preserves_thinking_only_for_exact_kimi_k3_route() {
        assert!(!should_strip_assistant_thinking(
            &ProviderId::Kimi,
            "kimi-k3"
        ));
        assert!(should_strip_assistant_thinking(
            &ProviderId::Kimi,
            "kimi-k2.6"
        ));
        assert!(should_strip_assistant_thinking(
            &ProviderId::OpenAi,
            "kimi-k3"
        ));
        assert!(should_strip_assistant_thinking(
            &ProviderId::OpenAiCompatible,
            "kimi-k3"
        ));
    }

    #[tokio::test]
    async fn dropping_parent_owner_aborts_spawned_agent_task() {
        struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for DropSignal {
            fn drop(&mut self) {
                if let Some(tx) = self.0.take() {
                    let _ = tx.send(());
                }
            }
        }

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
        let owner = AbortOnDropJoinHandle::new(tokio::spawn(async move {
            let _drop_signal = DropSignal(Some(dropped_tx));
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        }));
        started_rx.await.expect("child reached its running state");

        drop(owner);
        tokio::time::timeout(std::time::Duration::from_secs(1), dropped_rx)
            .await
            .expect("aborted child dropped promptly")
            .expect("drop signal delivered");
    }

    fn lock_runtime(name: &str) -> AgentRuntime {
        runtime(
            temp_config_dir(name),
            provider_config(ProviderId::Fake, "fake-ok", false),
        )
    }

    // OCEAN-182 (Fix 1): a panic inside a guarded section poisons the std Mutex
    // wrapping the registry. `session_lock` must recover via `into_inner()`
    // instead of `.expect()` — otherwise one panicked turn wedges EVERY future
    // turn on EVERY session for the life of the process.
    #[test]
    fn session_lock_survives_a_poisoned_registry() {
        let rt = lock_runtime("lock-poison");

        // Poison the std Mutex: panic while holding its guard, in a scoped
        // thread so the panic doesn't unwind the test itself.
        let locks = rt.session_locks.clone();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = locks.lock().unwrap();
            panic!("poison the registry while holding the lock");
        }));
        assert!(res.is_err(), "the scoped panic should have been caught");
        assert!(
            rt.session_locks.lock().is_err(),
            "registry mutex must now be poisoned"
        );

        // Despite the poison, handing out a session lock still works.
        let id = SessionId::new_v4();
        let lock = rt.session_lock(id);
        assert_eq!(
            Arc::strong_count(&lock),
            2,
            "the returned clone (1) + the map entry (1) == 2"
        );
    }

    // Voice phases 2/3: the handoff append must persist through a real
    // save→load round-trip and must report a missing session as `false`
    // (the daemon maps that to 404) instead of minting a phantom file.
    #[tokio::test]
    async fn append_session_message_persists_and_404s_unknown_ids() {
        let rt = lock_runtime("handoff-append");
        let cwd = temp_config_dir("handoff-append-ws");
        std::fs::create_dir_all(&cwd).unwrap();
        let (id, _, _) = rt
            .create_session(cwd.to_str().unwrap(), None)
            .expect("create session");

        assert!(rt
            .append_session_message(id, "[voice handoff] fix the header".into())
            .await
            .expect("append should succeed"));
        let detail = rt.session_detail(id).expect("reload session");
        let last = detail.transcript.last().expect("one transcript entry");
        assert_eq!(last.role, "user");
        assert_eq!(last.text, "[voice handoff] fix the header");

        assert!(
            !rt.append_session_message(SessionId::new_v4(), "ghost".into())
                .await
                .expect("unknown id is Ok(false), not an error"),
            "an unknown session must not be created by an append"
        );
    }

    // OCEAN-182 (Fix 2): idle entries (no in-flight turn holding a clone) must
    // be pruned so the registry doesn't grow unbounded on a long-lived daemon —
    // while an ACTIVELY-held lock is never pruned out from under its turn.
    #[test]
    fn session_lock_prunes_idle_entries_but_keeps_held_ones() {
        let rt = lock_runtime("lock-prune");

        // Hold several sessions' locks SIMULTANEOUSLY (clones kept alive), so
        // every entry is live (strong_count >= 2) across the touches and none
        // is pruned yet.
        let mut held: Vec<Arc<tokio::sync::Mutex<()>>> = Vec::new();
        let mut idle_ids = Vec::new();
        for _ in 0..5 {
            let id = SessionId::new_v4();
            idle_ids.push(id);
            held.push(rt.session_lock(id));
        }
        assert_eq!(
            rt.session_lock_count(),
            5,
            "all 5 entries are live while their clones are held"
        );

        // Drop every clone: now all 5 entries are idle (strong_count == 1).
        drop(held);

        // An actively-held session: keep its clone alive across the prune.
        let held_id = SessionId::new_v4();
        let _held = rt.session_lock(held_id); // strong_count == 2 (map + this clone)

        // Requesting a brand-new id triggers the prune. The 5 now-idle entries
        // are dropped; the held one survives; the new one is inserted.
        let new_id = SessionId::new_v4();
        let _new = rt.session_lock(new_id);

        for id in &idle_ids {
            assert!(
                !rt.session_locks
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .contains_key(id),
                "idle session {id} must have been pruned"
            );
        }
        assert_eq!(
            rt.session_lock_count(),
            2,
            "only the actively-held session and the freshly-requested one remain"
        );
        assert!(
            rt.session_locks
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains_key(&held_id),
            "an actively-held lock must NOT be pruned"
        );
        assert!(
            rt.session_locks
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains_key(&new_id),
            "the just-requested lock must be present"
        );
    }

    // The other half of the OCEAN-182 contract, and the acceptance criterion
    // issue #24 states alongside "no lost updates": serializing same-session
    // turns must NOT serialize different sessions. A timing race would be a
    // flaky way to assert that, so we assert the lock registry's shape
    // directly — holding session A's lane leaves B's lane free, and only A's
    // own re-entry reports busy.
    #[tokio::test]
    async fn session_lanes_are_per_session_so_distinct_sessions_never_block() {
        let rt = lock_runtime("lock-cross-session");
        let a = SessionId::new_v4();
        let b = SessionId::new_v4();

        // A turn on `a` holds a's lane for its whole load → run → save.
        let a_lease = rt.session_operation(a).await;

        // A second turn on `a` must be told the lane is busy rather than
        // racing the first one's read-modify-write.
        assert!(
            rt.try_session_operation(a).is_err(),
            "a second operation on the SAME session must report busy"
        );

        // A turn on a DIFFERENT session must not wait behind `a` at all.
        let b_lease = rt
            .try_session_operation(b)
            .expect("a distinct session must acquire its own lane immediately");

        // Both lanes are held at once — that is the parallelism guarantee.
        assert_eq!(rt.session_lock_count(), 2, "one live lane per session");

        // Releasing `a` frees only `a`; `b` stays held by its own turn.
        drop(a_lease);
        rt.try_session_operation(a)
            .expect("a's lane is free once its turn ends");
        assert!(
            rt.try_session_operation(b).is_err(),
            "b's lane is still held by its own in-flight turn"
        );
        drop(b_lease);
    }

    #[test]
    fn load_resumable_returns_none_for_unknown_session() {
        let config_dir = temp_config_dir("resumable-none");
        let result = session::load_resumable(&config_dir, SessionId::new_v4()).unwrap();
        assert!(result.is_none());
        std::fs::create_dir_all(session::sessions_dir(&config_dir).join("legacy")).unwrap();
        assert!(session::load_resumable(&config_dir, SessionId::new_v4())
            .unwrap()
            .is_none());
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn load_resumable_errors_when_sessions_root_is_a_file() {
        let config_dir = temp_config_dir("resumable-root-file");
        std::fs::create_dir_all(&config_dir).unwrap();
        let root = session::sessions_dir(&config_dir);
        std::fs::write(&root, b"not a directory").unwrap();

        assert!(session::load_resumable(&config_dir, SessionId::new_v4()).is_err());
        assert_eq!(std::fs::read(&root).unwrap(), b"not a directory");
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[cfg(unix)]
    #[test]
    fn load_resumable_discovery_errors_preserve_readable_duplicates() {
        use std::os::unix::fs::symlink;

        // A symlink through a regular file reliably produces ENOTDIR even
        // when tests run as root; chmod-based permission fixtures do not.
        for candidate_error in [false, true] {
            let config_dir = temp_config_dir("resumable-discovery-error");
            let root = session::sessions_dir(&config_dir);
            let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
            let s = session::Session::new(&model);
            let name = format!("{}.json", s.id);
            let json = serde_json::to_vec(&s).unwrap();
            let copies = [root.join("a").join(&name), root.join("b").join(&name)];
            for copy in &copies {
                std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
                std::fs::write(copy, &json).unwrap();
            }
            let obstacle = config_dir.join("regular-file");
            std::fs::write(&obstacle, b"not a directory").unwrap();
            let bad_link = if candidate_error {
                let bucket = root.join("inaccessible-candidate");
                std::fs::create_dir_all(&bucket).unwrap();
                bucket.join(&name)
            } else {
                root.join("inaccessible-bucket")
            };
            symlink(obstacle.join("child"), &bad_link).unwrap();

            let error = session::load_resumable(&config_dir, s.id).unwrap_err();
            assert_eq!(
                error.downcast_ref::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::NotADirectory
            );
            for copy in &copies {
                assert_eq!(std::fs::read(copy).unwrap(), json);
            }
            assert_eq!(
                std::fs::read_link(&bad_link).unwrap(),
                obstacle.join("child")
            );
            let _ = std::fs::remove_dir_all(config_dir);
        }
    }

    #[cfg(unix)]
    #[test]
    fn load_resumable_treats_dangling_bucket_and_candidate_as_absent() {
        use std::os::unix::fs::symlink;

        let config_dir = temp_config_dir("resumable-dangling");
        let root = session::sessions_dir(&config_dir);
        let bucket = root.join("legacy");
        std::fs::create_dir_all(&bucket).unwrap();
        let id = SessionId::new_v4();
        let missing = config_dir.join("missing");
        symlink(&missing, root.join("dangling-bucket")).unwrap();
        symlink(&missing, bucket.join(format!("{id}.json"))).unwrap();

        assert!(session::load_resumable(&config_dir, id).unwrap().is_none());
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[cfg(unix)]
    #[test]
    fn load_resumable_follows_readable_bucket_symlink() {
        use std::os::unix::fs::symlink;

        let config_dir = temp_config_dir("resumable-linked-bucket");
        let root = session::sessions_dir(&config_dir);
        let bucket = config_dir.join("linked-bucket");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&bucket).unwrap();
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
        let s = session::Session::new(&model);
        let path = bucket.join(format!("{}.json", s.id));
        std::fs::write(&path, serde_json::to_vec(&s).unwrap()).unwrap();
        symlink(&bucket, root.join("alias")).unwrap();

        assert_eq!(
            session::load_resumable(&config_dir, s.id)
                .unwrap()
                .unwrap()
                .id,
            s.id
        );
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn load_resumable_resolves_loose_legacy_copy_with_bucket_copy() {
        let config_dir = temp_config_dir("resumable-loose-legacy");
        let root = session::sessions_dir(&config_dir);
        let bucket = root.join("legacy");
        std::fs::create_dir_all(&bucket).unwrap();
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
        let mut s = session::Session::new(&model);
        let name = format!("{}.json", s.id);
        s.updated_ms = 1;
        let stale = bucket.join(&name);
        std::fs::write(&stale, serde_json::to_vec(&s).unwrap()).unwrap();
        s.updated_ms = 2;
        let latest = root.join(&name);
        std::fs::write(&latest, serde_json::to_vec(&s).unwrap()).unwrap();

        assert_eq!(
            session::load_resumable(&config_dir, s.id)
                .unwrap()
                .unwrap()
                .updated_ms,
            2
        );
        assert!(latest.exists());
        assert!(!stale.exists());
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[cfg(unix)]
    #[test]
    fn save_preserves_success_when_duplicate_discovery_fails() {
        use std::os::unix::fs::symlink;

        let config_dir = temp_config_dir("save-discovery-error");
        let root = session::sessions_dir(&config_dir);
        let orphan_bucket = root.join("orphan");
        std::fs::create_dir_all(&orphan_bucket).unwrap();
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
        let mut s = session::Session::new(&model);
        let orphan = orphan_bucket.join(format!("{}.json", s.id));
        let old_json = serde_json::to_vec(&s).unwrap();
        std::fs::write(&orphan, &old_json).unwrap();
        let obstacle = config_dir.join("regular-file");
        std::fs::write(&obstacle, b"not a directory").unwrap();
        symlink(obstacle.join("child"), root.join("inaccessible-bucket")).unwrap();

        s.replace_messages(vec![Message::user_text("saved despite cleanup failure")]);
        let written = session::save(&config_dir, &s).unwrap();
        let saved: session::Session =
            serde_json::from_slice(&std::fs::read(written).unwrap()).unwrap();
        assert_eq!(saved.id, s.id);
        assert_eq!(saved.messages.len(), 1);
        assert_eq!(std::fs::read(&orphan).unwrap(), old_json);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn load_resumable_errors_on_corrupt_session_instead_of_wiping_it() {
        let config_dir = temp_config_dir("resumable-corrupt");
        let id = SessionId::new_v4();
        let bucket = session::sessions_dir(&config_dir).join("legacy");
        std::fs::create_dir_all(&bucket).unwrap();
        // Simulate a partial/corrupt write of an existing transcript.
        std::fs::write(bucket.join(format!("{id}.json")), b"{ not valid json").unwrap();

        let result = session::load_resumable(&config_dir, id);
        assert!(
            result.is_err(),
            "corrupt session must error, not silently resolve to an empty session"
        );
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn save_then_load_resumable_roundtrips_messages() {
        let config_dir = temp_config_dir("resumable-roundtrip");
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
        let mut s = session::Session::new(&model);
        s.bind_workspace(Path::new("."));
        s.replace_messages(vec![Message::user_text("remember me")]);
        let id = s.id;
        session::save(&config_dir, &s).unwrap();

        let loaded = session::load_resumable(&config_dir, id).unwrap().unwrap();
        assert_eq!(loaded.messages.len(), 1);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn session_persists_and_roundtrips_client_type() {
        let config_dir = temp_config_dir("client-type-roundtrip");
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
        let mut s = session::Session::new(&model);
        s.bind_workspace(Path::new("."));
        s.client_type = Some("surface-tauri".into());
        let id = s.id;
        session::save(&config_dir, &s).unwrap();

        let loaded = session::load_resumable(&config_dir, id).unwrap().unwrap();
        assert_eq!(
            loaded.client_type.as_deref(),
            Some("surface-tauri"),
            "the session must remember which surface it was bound to so a \
             surface switch can be detected on the next turn"
        );
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn legacy_session_without_client_type_loads_as_none() {
        // A session file written before the client_type field existed must
        // still deserialize (serde default), not error.
        let config_dir = temp_config_dir("client-type-legacy");
        let id = SessionId::new_v4();
        let bucket = session::sessions_dir(&config_dir).join("legacy");
        std::fs::create_dir_all(&bucket).unwrap();
        let legacy = format!(
            r#"{{"id":"{id}","created_ms":0,"updated_ms":0,"model":"m","provider":"p","messages":[]}}"#
        );
        std::fs::write(bucket.join(format!("{id}.json")), legacy).unwrap();

        let loaded = session::load_resumable(&config_dir, id).unwrap().unwrap();
        assert!(loaded.client_type.is_none());
        let _ = std::fs::remove_dir_all(config_dir);
    }

    /// Test helper: every on-disk `<id>.json` across all workspace buckets
    /// plus the top-level sessions dir. Mirrors the loader's candidate walk so
    /// tests can assert the "one id == one file" invariant directly.
    fn session_files_for(config_dir: &Path, id: SessionId) -> Vec<PathBuf> {
        let name = format!("{id}.json");
        let root = session::sessions_dir(config_dir);
        let mut out = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&root) {
            for e in entries.flatten() {
                let p = e.path().join(&name);
                if p.exists() {
                    out.push(p);
                }
            }
        }
        let top = root.join(&name);
        if top.exists() {
            out.push(top);
        }
        out
    }

    /// Split-brain repro: one session id persisted as two files in different
    /// workspace buckets (an empty older stub + the real newer transcript).
    /// Loading by id must deterministically return the message-bearing copy
    /// and self-heal down to a single file. Under the old loader this was
    /// nondeterministic — `read_dir` order decided whether the empty stub or
    /// the real history won, flapping between "fresh session" and the truth
    /// mid-conversation with no daemon restart.
    #[test]
    fn load_resumable_resolves_split_brain_to_the_newest_message_bearing_file() {
        let config_dir = temp_config_dir("split-brain-load");
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
        let id = SessionId::new_v4();

        // Empty stub in bucket A — older.
        let bucket_a = session::sessions_dir(&config_dir)
            .join(session::workspace_slug(Path::new("/fake/ws-split-a")));
        std::fs::create_dir_all(&bucket_a).unwrap();
        let mut stub = session::Session::new_with_id(id, &model);
        stub.workspace_root = Some("/fake/ws-split-a".into());
        stub.updated_ms = 1000;
        std::fs::write(
            bucket_a.join(format!("{id}.json")),
            serde_json::to_string(&stub).unwrap(),
        )
        .unwrap();

        // Real transcript in bucket B — newer, one message.
        let bucket_b = session::sessions_dir(&config_dir)
            .join(session::workspace_slug(Path::new("/fake/ws-split-b")));
        std::fs::create_dir_all(&bucket_b).unwrap();
        let mut real = session::Session::new_with_id(id, &model);
        real.workspace_root = Some("/fake/ws-split-b".into());
        real.replace_messages(vec![Message::user_text("the real first turn")]);
        real.updated_ms = 5000;
        std::fs::write(
            bucket_b.join(format!("{id}.json")),
            serde_json::to_string(&real).unwrap(),
        )
        .unwrap();

        assert_eq!(
            session_files_for(&config_dir, id).len(),
            2,
            "test setup: two files for one id must exist"
        );

        let loaded = session::load_resumable(&config_dir, id)
            .expect("load must not error")
            .expect("session must be found");
        assert_eq!(
            loaded.messages.len(),
            1,
            "split-brain load must return the message-bearing copy, not the empty stub"
        );
        assert_eq!(loaded.updated_ms, 5000);

        // Self-heal: the loser must be gone so the next load is deterministic.
        let remaining = session_files_for(&config_dir, id);
        assert_eq!(
            remaining.len(),
            1,
            "self-heal must collapse duplicate files to one; got {remaining:?}"
        );
        assert_eq!(
            remaining[0],
            bucket_b.join(format!("{id}.json")),
            "the newest, message-bearing copy must be the survivor"
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    /// save() must write the canonical bucket AND purge any stale `<id>.json`
    /// left in another bucket — the orphan from a pre-fix rebind. One id must
    /// resolve to exactly one loadable file after every save.
    #[test]
    fn save_removes_orphaned_duplicate_session_files_across_buckets() {
        let config_dir = temp_config_dir("split-brain-save-collapses");
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
        let id = SessionId::new_v4();

        // Seed an orphan in bucket A (as a prior rebind would have left).
        let bucket_a = session::sessions_dir(&config_dir)
            .join(session::workspace_slug(Path::new("/fake/ws-save-a")));
        let bucket_b = session::sessions_dir(&config_dir)
            .join(session::workspace_slug(Path::new("/fake/ws-save-b")));
        std::fs::create_dir_all(&bucket_a).unwrap();
        std::fs::create_dir_all(&bucket_b).unwrap();
        let mut stale = session::Session::new_with_id(id, &model);
        stale.workspace_root = Some("/fake/ws-save-a".into());
        stale.updated_ms = 1000;
        std::fs::write(
            bucket_a.join(format!("{id}.json")),
            serde_json::to_string(&stale).unwrap(),
        )
        .unwrap();

        // Save the canonical session bound to bucket B.
        let mut canonical = session::Session::new_with_id(id, &model);
        canonical.workspace_root = Some("/fake/ws-save-b".into());
        canonical.replace_messages(vec![Message::user_text("canonical history")]);
        let written = session::save(&config_dir, &canonical).unwrap();
        assert_eq!(written, bucket_b.join(format!("{id}.json")));

        let remaining = session_files_for(&config_dir, id);
        assert_eq!(
            remaining.len(),
            1,
            "save must leave exactly one file for the id; got {remaining:?}"
        );

        let loaded = session::load_resumable(&config_dir, id).unwrap().unwrap();
        assert_eq!(
            loaded.messages.len(),
            1,
            "the surviving file must be the canonical one"
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    /// The original split-brain mechanism: `bind_workspace` rebinds to a new
    /// workspace_root, then save() wrote the new bucket but left the OLD
    /// bucket's file behind. Verify rebind + save moves the file: old bucket
    /// empty, new bucket holds it, full history intact.
    #[test]
    fn bind_workspace_rebind_moves_session_file_without_leaving_orphan() {
        let config_dir = temp_config_dir("rebind-moves-file");
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
        let id = SessionId::new_v4();

        // First bind + save in workspace A.
        let mut s = session::Session::new_with_id(id, &model);
        s.workspace_root = Some("/fake/ws-rebind-a".into());
        s.replace_messages(vec![Message::user_text("turn one")]);
        session::save(&config_dir, &s).unwrap();
        let bucket_a = session::sessions_dir(&config_dir)
            .join(session::workspace_slug(Path::new("/fake/ws-rebind-a")));
        assert!(
            bucket_a.join(format!("{id}.json")).exists(),
            "pre-rebind file must exist in bucket A"
        );

        // Rebind to workspace B (mimics `cd /project-b && ocean --resume <id>`).
        s.workspace_root = Some("/fake/ws-rebind-b".into());
        let mut msgs = s.messages.clone();
        msgs.push(Message::user_text("turn two"));
        s.replace_messages(msgs);
        session::save(&config_dir, &s).unwrap();

        assert!(
            !bucket_a.join(format!("{id}.json")).exists(),
            "rebind must not leave an orphan in the old bucket"
        );

        let remaining = session_files_for(&config_dir, id);
        assert_eq!(
            remaining.len(),
            1,
            "exactly one file after rebind; got {remaining:?}"
        );

        let loaded = session::load_resumable(&config_dir, id).unwrap().unwrap();
        assert_eq!(
            loaded.messages.len(),
            2,
            "history must survive the rebind move intact"
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    /// Happy path untouched: repeated saves to the same workspace keep exactly
    /// one file and load the latest content. Guards against the cleanup logic
    /// accidentally nuking the in-bucket file on a normal save.
    #[test]
    fn save_in_a_single_bucket_is_idempotent_and_leaves_one_file() {
        let config_dir = temp_config_dir("single-bucket-untouched");
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
        let id = SessionId::new_v4();

        let mut s = session::Session::new_with_id(id, &model);
        s.workspace_root = Some("/fake/ws-single".into());
        s.replace_messages(vec![Message::user_text("first")]);
        session::save(&config_dir, &s).unwrap();
        assert_eq!(session_files_for(&config_dir, id).len(), 1);

        let mut msgs = s.messages.clone();
        msgs.push(Message::user_text("second"));
        s.replace_messages(msgs);
        session::save(&config_dir, &s).unwrap();
        assert_eq!(
            session_files_for(&config_dir, id).len(),
            1,
            "same-bucket re-save must not create a duplicate"
        );

        let loaded = session::load_resumable(&config_dir, id).unwrap().unwrap();
        assert_eq!(loaded.messages.len(), 2);

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[tokio::test]
    async fn missing_credential_preflight_names_ocean_provider_and_model() {
        let config_dir = temp_config_dir("missing-credential");
        // Inject an EMPTY environment so provider failover (OCEAN-275) finds no
        // ready alternate — the deterministic all-degraded path. Without this the
        // turn could reroute to whatever real provider credential happens to be in
        // the test process env, making the assertion non-hermetic.
        let runtime = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
            Some(ProviderEnv::default()),
        );

        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: "hello".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(false),
            )
            .await;

        // The turn fails clearly, and the message still names the degraded
        // provider+model (the original contract) while now also flagging the
        // all-degraded condition (no ready fallback).
        assert!(!res.ok);
        assert!(res.stderr.contains("all providers degraded"));
        assert!(res.stderr.contains("provider deepseek"));
        assert!(res.stderr.contains("deepseek-v4-pro"));
        assert!(!res.stderr.contains("provider openai"));
        assert!(runtime.list_sessions(None).unwrap().is_empty());
        let missing = runtime.session_detail(SessionId::new_v4()).unwrap_err();
        assert!(missing.to_string().contains("not found"));
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[tokio::test]
    async fn a_policy_hook_that_is_not_in_effect_refuses_the_turn() {
        let config_dir = temp_config_dir("policy-hook-broken");
        std::fs::create_dir_all(&config_dir).unwrap();
        let mut runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        let request = || prompt_req("hello", None);
        let control = || PromptControl::new(Arc::new(ocean_runtime::AllowAllPolicy));
        let allowed = runtime.prompt(request(), control()).await;
        assert!(allowed.ok, "{}", allowed.stderr);
        let saved = runtime.list_sessions(None).unwrap().len();

        let rule = "[[hooks.Stopp]]\ncommand = 'check'\non_failure = 'block'\n";
        std::fs::write(config_dir.join("ocean.toml"), rule).unwrap();
        runtime.settings = Arc::new(Settings::load(&config_dir));
        let refused = runtime.prompt(request(), control()).await;
        assert!(!refused.ok);
        assert_eq!(refused.stop_reason, "policy_hook_broken");
        assert!(refused.stdout.is_empty());
        assert!(refused.failure_message().contains("hooks, line 1"));
        assert_eq!(runtime.list_sessions(None).unwrap().len(), saved);

        let _ = std::fs::remove_dir_all(config_dir);
    }

    // OCEAN-275 end-to-end: a turn whose PRIMARY provider is degraded is routed
    // through `prompt()` to a ready alternate and SUCCEEDS, rather than failing.
    /// Stop hooks (the ocean-hooks seam): a configured `[[hooks.Stop]]` command
    /// that blocks the stop must continue the session with the hook's reason as
    /// the next user message, and a hook honoring `stop_hook_active: true`
    /// (blocking only the first firing) must yield exactly ONE continuation —
    /// proving the flag is passed on re-entry and the loop terminates without
    /// hitting the hard bound. Runs on the no-network fake provider.
    #[tokio::test]
    async fn stop_hook_block_runs_one_continuation_turn_then_stops() {
        let config_dir = temp_config_dir("stop-hook-continuation");
        std::fs::create_dir_all(&config_dir).unwrap();

        // A hook that blocks the FIRST stop and honors stop_hook_active on the
        // continuation's stop (the stitchpad-style self-limit).
        let hook_path = config_dir.join("stop-hook-test.sh");
        std::fs::write(
            &hook_path,
            "#!/bin/sh\ninput=$(cat)\ncase \"$input\" in\n  *'\"stop_hook_active\":true'*) exit 0 ;;\nesac\nprintf '{\"decision\":\"block\",\"reason\":\"hook continuation ping\"}\\n'\n",
        )
        .unwrap();

        let mut runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        runtime.settings = stop_hook(&hook_path, &[]);

        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: "hello".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(false),
            )
            .await;

        assert!(res.ok, "turn should succeed, got stderr: {}", res.stderr);
        // Exactly two fake echoes: the operator turn + ONE hook continuation.
        assert_eq!(
            res.stdout.matches("OCEAN_FAKE_OK").count(),
            2,
            "expected exactly one stop-hook continuation, stdout: {}",
            res.stdout
        );
        // The continuation's user message is the hook's reason, persisted on the
        // same session transcript.
        let session_id = res.session_id.expect("session id");
        let session = session::load_resumable(&config_dir, session_id)
            .unwrap()
            .expect("session persisted");
        let transcript = serde_json::to_string(&session.messages).unwrap();
        assert!(
            transcript.contains("hook continuation ping"),
            "hook reason must land on the transcript, got: {transcript}"
        );
        let _ = std::fs::remove_dir_all(config_dir);
    }

    /// TASK-40 (prompt path / `POST /v1/prompt` + `POST /v1/requests`): the daemon
    /// prepends the Longhouse advisory to `req.prompt` before the runtime persists
    /// the turn, but threads the ORIGINAL prompt through `PromptControl` as the
    /// display title. The persisted session `title` must be the original — not the
    /// injected boilerplate that made every session share one label — while the
    /// stored first message still carries the composed prompt the model saw.
    #[tokio::test]
    async fn session_title_derives_from_display_title_not_composed_prompt() {
        let config_dir = temp_config_dir("title-from-display-title");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        // Shape of the daemon-composed prompt: the Longhouse advisory block, a
        // blank line, then the user's actual words.
        let composed = "Longhouse consult (advisory — relevant skills/SOPs for this turn):\n\
                        - some-skill\n\nfix the flaky parser test";
        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: composed.into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(false)
                    .with_display_title(Some("fix the flaky parser test".into())),
            )
            .await;
        assert!(res.ok, "fake turn should succeed: {}", res.stderr);
        let session_id = res.session_id.expect("session id");
        let session = session::load_resumable(&config_dir, session_id)
            .unwrap()
            .expect("session persisted");
        assert_eq!(
            session.title.as_deref(),
            Some("fix the flaky parser test"),
            "title must derive from the display title, not the composed prompt"
        );
        // History is untouched: the model still saw the composed prompt.
        let transcript = serde_json::to_string(&session.messages).unwrap();
        assert!(
            transcript.contains("Longhouse consult (advisory"),
            "persisted first message must keep the composed prompt"
        );
        // The read-side label (what the switcher renders) matches the title.
        let detail = runtime.session_detail(session_id).unwrap();
        assert_eq!(detail.title, "fix the flaky parser test");
        let _ = std::fs::remove_dir_all(config_dir);
    }

    /// TASK-40 (agent_turn path / `POST /v1/agent/turns`): the agent-turn handler
    /// composes room/operator guidance AND the Longhouse advisory into the
    /// persisted prompt, yet threads the ORIGINAL prompt as the display title
    /// (`with_display_title(Some(prompt.clone()))`, captured before any layer).
    /// Same runtime seam as the prompt path — this proves the title survives ANY
    /// stacked prepend layer, so guidance layering can't pollute it either.
    #[tokio::test]
    async fn session_title_survives_guidance_and_longhouse_layers() {
        let config_dir = temp_config_dir("title-survives-layers");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        let composed = "Room guidance: be terse.\n\n\
                        Longhouse consult (advisory — skills):\n- some-skill\n\nland the migration";
        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: composed.into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: Some("tui".into()),
                    decision_token: None,
                },
                PromptControl::yolo(false).with_display_title(Some("land the migration".into())),
            )
            .await;
        assert!(res.ok, "fake turn should succeed: {}", res.stderr);
        let session_id = res.session_id.expect("session id");
        let session = session::load_resumable(&config_dir, session_id)
            .unwrap()
            .expect("session persisted");
        assert_eq!(
            session.title.as_deref(),
            Some("land the migration"),
            "title must survive guidance + Longhouse layering"
        );
        let _ = std::fs::remove_dir_all(config_dir);
    }

    // The injected env makes `fake-ok` the configured fallback — it's ready with
    // no credential and runs the no-network fake path, so this exercises the full
    // selection-time failover wiring deterministically.
    #[tokio::test]
    async fn prompt_fails_over_degraded_primary_to_ready_alternate_and_succeeds() {
        let config_dir = temp_config_dir("failover-success");
        let env = provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]);
        let runtime = runtime_with_env(
            config_dir.clone(),
            // Primary deepseek with NO credential → degraded at selection.
            provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
            Some(env),
        );

        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: "hello".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(false),
            )
            .await;

        // Rerouted to the ready fake-ok alternate → the turn succeeds.
        assert!(
            res.ok,
            "degraded primary should fail over to the ready alternate, got stderr: {}",
            res.stderr
        );
        assert!(res.stdout.contains("OCEAN_FAKE_OK"));
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn mesh_fallback_compatibility_skips_native_cli_with_client_tools() {
        let native = provider_config(ProviderId::Grok, "grok-4.7", false);
        let api = provider_config(ProviderId::Ollama, "fixture", false);
        let control =
            PromptControl::yolo(true).with_extra_tools(vec![tool("plugin__factory__fixture")]);
        let selected = compatible_fallback(vec![native.clone(), api], &control, ".")
            .expect("the API route can serve the turn");
        assert_eq!(
            selected.provider_config.selection.provider,
            ProviderId::Ollama
        );
        assert!(compatible_fallback(vec![native.clone()], &control, ".").is_none());

        let unrestricted = PromptControl::yolo(true);
        let selected = compatible_fallback(vec![native], &unrestricted, ".")
            .expect("an unrestricted turn can still use the native route");
        assert_eq!(selected.model.api, "native-cli");
    }

    #[tokio::test]
    async fn mesh_fallback_keeps_factory_tools_and_reports_unavailable_without_an_alternate() {
        for fallback in ["cursor/auto,ollama/fixture", "cursor/auto"] {
            let dir = tempfile::tempdir().unwrap();
            let env = provider_env(&[
                ("OCEAN_MESH_PEERS", "studio=http://studio.example.test/v1"),
                ("OCEAN_LOCAL_FALLBACK", fallback),
                ("OCEAN_PROVIDER_FALLBACK", "cursor/auto"),
                (
                    "OCEAN_LOCAL_CONTEXT_WINDOWS",
                    r#"{"mesh/qwen4-uncensored:35b-a3b-q4km@studio":32768,"ollama/fixture":32768}"#,
                ),
            ]);
            let mut runtime = runtime_with_env(
                dir.path().to_path_buf(),
                provider_config(ProviderId::Cursor, "auto", false),
                Some(env),
            );
            runtime.test_dispatch_status.insert("mesh", 503);
            let tools = Arc::new(std::sync::Mutex::new(Vec::new()));
            runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(
                StrictToolCaptureProvider(tools.clone()),
            )));

            let mut req = prompt_req("hello", None);
            req.cwd = dir.path().display().to_string();
            let response = runtime
                .prompt(
                    req,
                    PromptControl::yolo(false)
                        .with_model_id(Some("mesh/qwen4-uncensored:35b-a3b-q4km@studio".into()))
                        .with_strict_tool_allowlist(vec!["plugin__factory__fixture".into()])
                        .with_extra_tools(vec![tool("plugin__factory__fixture")]),
                )
                .await;

            let attempts = runtime.test_dispatch_attempts.lock().unwrap();
            if fallback.contains("ollama") {
                assert!(response.ok, "{}", response.stderr);
                assert!(response.stdout.contains("done"));
                assert!(response.terminal_error.is_none());
                assert_eq!(*attempts, ["mesh", "ollama"]);
                let seen = tools.lock().unwrap();
                assert_eq!(seen.len(), 1);
                assert!(seen[0]
                    .iter()
                    .any(|name| name == "plugin__factory__fixture"));
                let detail = runtime
                    .session_detail(response.session_id.unwrap())
                    .unwrap();
                assert_eq!(detail.provider, "mesh");
                assert_eq!(detail.effective_provider.as_deref(), Some("ollama"));
            } else {
                assert!(!response.ok);
                assert_eq!(response.code, Some(503));
                assert_eq!(
                    response.terminal_error.as_deref(),
                    Some("The mesh model is not answering.")
                );
                assert_eq!(*attempts, ["mesh"]);
            }
        }
    }

    #[tokio::test]
    async fn agent_fallback_limits_selection_and_pre_stream_substitutions() {
        for primary_ready in [false, true] {
            for (manifest, allowed) in [
                ("fallback = 'none'", false),
                ("fallback = ['mesh/allowed']", false),
                ("fallback = ['ollama/allowed']", true),
                ("fallback = ['allowed']", true),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let mut vars = vec![
                    (
                        "OCEAN_PROVIDER_FALLBACK",
                        "fake-ok,ollama/skipped,ollama/allowed",
                    ),
                    ("OCEAN_LOCAL_CONTEXT_WINDOWS", r#"{"ollama/allowed":32768}"#),
                ];
                if primary_ready {
                    vars.push(("DEEPSEEK_API_KEY", "fixture"));
                }
                let mut runtime = runtime_with_env(
                    dir.path().to_path_buf(),
                    provider_config(ProviderId::Fake, "fake-ok", false),
                    Some(provider_env(&vars)),
                );
                runtime.test_dispatch_status.insert("deepseek", 429);
                let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
                runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(
                    StrictToolCaptureProvider(calls.clone()),
                )));
                let config: agentdir::AgentConfig = toml::from_str(manifest).unwrap();
                let response = runtime
                    .prompt(
                        prompt_req("hello", None),
                        PromptControl::yolo(true)
                            .with_agent_model(Some("fake-ok".into()))
                            .with_model_id(Some("deepseek/deepseek-v4-pro".into()))
                            .with_agent_fallback(config.fallback),
                    )
                    .await;
                let mut expected = Vec::new();
                if primary_ready {
                    expected.push("deepseek");
                }
                if allowed {
                    expected.push("ollama");
                    assert!(response.ok, "{}", response.stderr);
                    let detail = runtime
                        .session_detail(response.session_id.unwrap())
                        .unwrap();
                    assert_eq!(detail.effective_model.as_deref(), Some("allowed"));
                    assert_eq!(detail.requested_model.as_deref(), Some("deepseek-v4-pro"));
                } else {
                    let error = response.terminal_error.as_deref().expect("terminal error");
                    assert!(error.contains("deepseek-v4-pro"), "{error}");
                    let reason = if primary_ready {
                        "rate limited"
                    } else {
                        "credential"
                    };
                    assert!(error.contains(reason), "{error}");
                    assert!(
                        error.contains(if manifest.contains("none") {
                            "this agent allows no stand-in"
                        } else {
                            "no stand-in allowed by this agent is ready"
                        }),
                        "{error}"
                    );
                    assert!(response.tool_activity.is_empty());
                }
                assert_eq!(*runtime.test_dispatch_attempts.lock().unwrap(), expected);
                assert_eq!(calls.lock().unwrap().len(), usize::from(allowed));
            }
        }
    }

    #[tokio::test]
    async fn restricted_agent_fallback_reports_login_refusal_and_unresolved_model() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = runtime_with_env(
            dir.path().to_path_buf(),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(provider_env(&[
                ("DEEPSEEK_API_KEY", "fixture"),
                ("OCEAN_PROVIDER_FALLBACK", "fake-ok"),
            ])),
        );
        runtime.test_dispatch_status.insert("deepseek", 401);
        let config: agentdir::AgentConfig = toml::from_str("fallback = 'none'").unwrap();
        let control = PromptControl::yolo(true).with_agent_fallback(config.fallback);

        let response = runtime
            .prompt(
                prompt_req("hello", None),
                control
                    .clone()
                    .with_agent_model(Some("missing-provider/unknown-model".into())),
            )
            .await;
        let error = response
            .terminal_error
            .as_deref()
            .expect("model resolution error");
        assert!(error.contains("missing-provider/unknown-model"), "{error}");
        assert!(runtime.test_dispatch_attempts.lock().unwrap().is_empty());

        let response = runtime
            .prompt(
                prompt_req("hello", None),
                control.with_agent_model(Some("deepseek/deepseek-v4-pro".into())),
            )
            .await;
        assert_eq!(response.code, Some(401));
        assert_eq!(
            response.terminal_error.as_deref(),
            Some("deepseek-v4-pro is not available (provider refused login)"),
        );
        assert_eq!(
            *runtime.test_dispatch_attempts.lock().unwrap(),
            ["deepseek"]
        );
    }

    #[tokio::test]
    async fn agent_fallback_reports_both_failures_after_a_selection_reroute() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = runtime_with_env(
            dir.path().to_path_buf(),
            provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
            Some(provider_env(&[
                ("OCEAN_PROVIDER_FALLBACK", "ollama/fixture,fake-ok"),
                ("OCEAN_LOCAL_CONTEXT_WINDOWS", r#"{"ollama/fixture":32768}"#),
            ])),
        );
        runtime.test_dispatch_status.insert("ollama", 503);
        let response = runtime
            .prompt(
                prompt_req("hello", None),
                PromptControl::yolo(true).with_agent_fallback(Some(
                    agentdir::ModelFallback::Allow(vec!["ollama/fixture".into()]),
                )),
            )
            .await;
        let error = response.terminal_error.as_deref().expect("terminal error");
        assert!(error.contains("deepseek-v4-pro could not run"), "{error}");
        assert!(error.contains("missing credential"), "{error}");
        assert!(
            error.contains("fixture is not available (server error)"),
            "{error}"
        );
        assert_eq!(*runtime.test_dispatch_attempts.lock().unwrap(), ["ollama"]);
    }

    /// `exact_model` runs the requested model or fails with the bare provider
    /// error, also for an agent whose own policy allows a stand-in.
    #[tokio::test]
    async fn exact_model_refuses_every_fallback_and_keeps_the_provider_error() {
        for policy in [
            None,
            Some(agentdir::ModelFallback::Allow(vec!["fake-ok".into()])),
        ] {
            for (model, provider, status, error) in [
                (
                    "deepseek/deepseek-v4-pro",
                    "deepseek",
                    Some(429),
                    "provider error: ",
                ),
                (
                    "deepseek/deepseek-v4-pro",
                    "deepseek",
                    Some(401),
                    "provider error: ",
                ),
                ("mesh/fixture@studio", "mesh", Some(503), "provider error: "),
                (
                    "deepseek/deepseek-v4-pro",
                    "deepseek",
                    None,
                    "provider readiness failed for provider deepseek",
                ),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let mut vars = vec![
                    ("OCEAN_PROVIDER_FALLBACK", "fake-ok"),
                    ("OCEAN_LOCAL_FALLBACK", "ollama/fixture"),
                    ("OCEAN_MESH_PEERS", "studio=http://studio.example.test/v1"),
                    (
                        "OCEAN_LOCAL_CONTEXT_WINDOWS",
                        r#"{"mesh/fixture@studio":32768,"ollama/fixture":32768}"#,
                    ),
                ];
                if status.is_some() {
                    vars.push(("DEEPSEEK_API_KEY", "fixture"));
                }
                let mut runtime = runtime_with_env(
                    dir.path().to_path_buf(),
                    provider_config(ProviderId::Fake, "fake-ok", false),
                    Some(provider_env(&vars)),
                );
                if let Some(status) = status {
                    runtime.test_dispatch_status.insert(provider, status);
                }
                let (event_tx, mut events) = mpsc::unbounded_channel();
                let response = runtime
                    .prompt(
                        prompt_req("hello", None),
                        PromptControl::yolo(true)
                            .with_model_id(Some(model.into()))
                            .with_agent_fallback(policy.clone())
                            .with_exact_model(true)
                            .with_event_sink(event_tx),
                    )
                    .await;
                assert!(!response.ok, "{model} {status:?}");
                assert!(
                    response.failure_message().starts_with(error),
                    "{model} {status:?}: {}",
                    response.failure_message()
                );
                assert!(!std::iter::from_fn(|| events.try_recv().ok())
                    .any(|event| matches!(event, AgentEvent::ModelRerouted { .. })));
                let attempts = runtime.test_dispatch_attempts.lock().unwrap();
                assert_eq!(attempts.len(), usize::from(status.is_some()));
                assert!(attempts.iter().all(|attempt| *attempt == provider));
            }
        }

        // An agent model that no longer resolves is not replaced by the global one.
        let dir = tempfile::tempdir().unwrap();
        let runtime = runtime_with_env(
            dir.path().to_path_buf(),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(provider_env(&[])),
        );
        let response = runtime
            .prompt(
                prompt_req("hello", None),
                PromptControl::yolo(true)
                    .with_agent_model(Some("missing-provider/unknown-model".into()))
                    .with_exact_model(true),
            )
            .await;
        assert!(!response.ok);
        assert!(
            response
                .failure_message()
                .contains("missing-provider/unknown-model"),
            "{}",
            response.failure_message()
        );
        assert!(runtime.test_dispatch_attempts.lock().unwrap().is_empty());
    }

    /// `exact_model` names a model, not a login: a limited login still hands
    /// the request to the next one.
    #[tokio::test]
    async fn exact_model_still_uses_the_next_login_of_the_same_provider() {
        fn main_limited(
            _: &Model,
            options: &ocean_protocol::StreamOptions,
        ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
            if options.api_key.as_deref() == Some("exact-main") {
                return Err(ocean_protocol::Error::ProviderError {
                    status: 429,
                    body: "slow down".into(),
                });
            }
            Ok(Box::pin(futures::stream::iter([Ok(
                ocean_protocol::AssistantMessageEvent::Done {
                    reason: ocean_protocol::StopReason::Stop,
                    message: scripted_assistant("backup served"),
                },
            )])))
        }

        let dir = tempfile::tempdir().unwrap();
        let auth_file = dir.path().join("auth.json");
        std::fs::write(&auth_file, r#"{"deepseek#2":{"api_key":"exact-backup"}}"#).unwrap();
        let mut env = provider_env(&[
            ("DEEPSEEK_API_KEY", "exact-main"),
            ("OCEAN_PROVIDER_FALLBACK", "fake-ok"),
        ]);
        env.auth_file = Some(auth_file);
        let runtime = runtime_with_env(
            dir.path().to_path_buf(),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(env),
        );
        let (event_tx, mut events) = mpsc::unbounded_channel();
        account_pool::test_stub::set(Some(main_limited));
        let response = runtime
            .prompt(
                prompt_req("hello", None),
                PromptControl::yolo(true)
                    .with_model_id(Some("deepseek/deepseek-v4-pro".into()))
                    .with_exact_model(true)
                    .with_event_sink(event_tx),
            )
            .await;
        account_pool::test_stub::set(None);
        assert!(response.ok, "{}", response.stderr);
        assert!(response.stdout.contains("backup served"));
        assert_eq!(
            *runtime.test_dispatch_attempts.lock().unwrap(),
            ["deepseek"]
        );
        let events: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::AccountSwitched { from, to, .. } if from == "main" && to == "2"
        )));
        assert!(!events
            .iter()
            .any(|event| matches!(event, AgentEvent::ModelRerouted { .. })));
    }

    #[tokio::test]
    async fn mesh_fallback_respects_agent_policy() {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime = runtime_with_env(
            dir.path().to_path_buf(),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(provider_env(&[
                ("OCEAN_MESH_PEERS", "studio=http://studio.example.test/v1"),
                ("OCEAN_LOCAL_FALLBACK", "ollama/fixture"),
                (
                    "OCEAN_LOCAL_CONTEXT_WINDOWS",
                    r#"{"mesh/fixture@studio":32768}"#,
                ),
            ])),
        );
        runtime.test_dispatch_status.insert("mesh", 503);
        let config: agentdir::AgentConfig = toml::from_str("fallback = 'none'").unwrap();
        let response = runtime
            .prompt(
                prompt_req("hello", None),
                PromptControl::yolo(true)
                    .with_agent_model(Some("mesh/fixture@studio".into()))
                    .with_agent_fallback(config.fallback),
            )
            .await;
        assert_eq!(
            response.terminal_error.as_deref(),
            Some(
                "fixture@studio is not available (server error) and this agent allows no stand-in"
            ),
        );
        assert_eq!(*runtime.test_dispatch_attempts.lock().unwrap(), ["mesh"]);
        assert!(response.tool_activity.is_empty());
    }

    // A selection-time reroute must be visible in the persisted session record,
    // so a client reading `GET /v1/sessions/{id}` afterwards can see the model
    // it asked for was not the model that actually ran.
    #[tokio::test]
    async fn selection_failover_reroute_is_recorded_in_session_detail() {
        let config_dir = temp_config_dir("failover-recorded");
        let env = provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]);
        let runtime = runtime_with_env(
            config_dir.clone(),
            // Primary deepseek with NO credential → degraded at selection.
            provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
            Some(env),
        );

        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: "hello".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(false),
            )
            .await;

        assert!(res.ok, "rerouted turn should succeed: {}", res.stderr);
        let session_id = res.session_id.expect("session id");
        let detail = runtime.session_detail(session_id).expect("session detail");

        // The session's durable selection is the REQUESTED route (a session
        // minted by a rerouted turn pins what selection would have run, not
        // the substitute), and the separate effective fields report what
        // actually ran.
        assert_eq!(detail.model, "deepseek-v4-pro");
        assert_eq!(detail.provider, "deepseek");
        assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
        assert_eq!(detail.effective_provider.as_deref(), Some("fake"));
        // ...and also the REQUESTED model it rerouted away from, plus a reason.
        assert_eq!(detail.requested_model.as_deref(), Some("deepseek-v4-pro"));
        assert!(
            detail
                .reroute_reason
                .as_deref()
                .is_some_and(|r| r.contains("degraded")),
            "reroute reason must be persisted, got: {:?}",
            detail.reroute_reason
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    fn prompt_req(prompt: &str, session_id: Option<SessionId>) -> PromptRequest {
        PromptRequest {
            prompt: prompt.into(),
            images: None,
            request_id: None,
            session_id,
            create_if_missing: true,
            max_turns: None,
            yolo: false,
            cwd: ".".into(),
            project_id: None,
            client_type: None,
            decision_token: None,
        }
    }

    // A pre-stream 429 from a credentialed primary must fail over once to a
    // ready alternate, and the persisted session must record (F1) a FIXED reason
    // class — never the raw provider error body — and (F3) the model that
    // actually produced the response in a separate effective field, while the
    // durable `model`/`provider` pin stays the requested primary.
    #[tokio::test]
    async fn pre_stream_reroute_records_fixed_reason_and_effective_model() {
        let config_dir = temp_config_dir("failover-prestream");
        let env = provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]);
        let mut runtime = runtime_with_env(
            config_dir.clone(),
            // Credentialed primary → READY at selection, so the pre-stream seam
            // (not selection-time failover) is what fires.
            provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", true),
            Some(env),
        );
        runtime.test_dispatch_status.insert("deepseek", 429);

        let res = runtime
            .prompt(prompt_req("hello", None), PromptControl::yolo(false))
            .await;

        assert!(
            res.ok,
            "pre-stream rerouted turn should succeed: {}",
            res.stderr
        );
        let detail = runtime
            .session_detail(res.session_id.expect("session id"))
            .expect("session detail");

        // F3: the separate effective fields report the model that actually
        // answered (fake-ok); the session's durable pin stays the primary that
        // was requested (deepseek-v4-pro) — a failover must not become durable.
        assert_eq!(detail.model, "deepseek-v4-pro");
        assert_eq!(detail.provider, "deepseek");
        assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
        assert_eq!(detail.effective_provider.as_deref(), Some("fake"));
        // F1: a fixed reason class — never the provider error body.
        assert_eq!(detail.reroute_reason.as_deref(), Some("rate limited"));
        assert_eq!(detail.requested_model.as_deref(), Some("deepseek-v4-pro"));

        let _ = std::fs::remove_dir_all(config_dir);
    }

    // An ordinary later turn (no reroute) must CLEAR a previous reroute's
    // requested_model/reroute_reason, not leave them sticky on the session.
    #[tokio::test]
    async fn ordinary_turn_clears_previous_reroute_fields() {
        let config_dir = temp_config_dir("failover-clear");

        // Turn 1: degraded deepseek reroutes to fake-ok → records a reroute.
        let runtime = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
            Some(provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")])),
        );
        let res = runtime
            .prompt(prompt_req("hello", None), PromptControl::yolo(false))
            .await;
        assert!(res.ok, "{}", res.stderr);
        let session_id = res.session_id.expect("session id");
        let detail = runtime.session_detail(session_id).expect("detail");
        assert_eq!(detail.requested_model.as_deref(), Some("deepseek-v4-pro"));

        // Turn 2: resume the SAME session on a ready fake-ok primary — an
        // ordinary turn that runs on its requested model and must not reroute.
        let runtime2 = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(provider_env(&[])),
        );
        let res2 = runtime2
            .prompt(
                prompt_req("again", Some(session_id)),
                PromptControl::yolo(false),
            )
            .await;
        assert!(res2.ok, "{}", res2.stderr);
        let detail2 = runtime2.session_detail(session_id).expect("detail");
        assert_eq!(
            detail2.requested_model, None,
            "an ordinary turn must clear the previous requested_model"
        );
        assert_eq!(
            detail2.reroute_reason, None,
            "an ordinary turn must clear the previous reroute_reason"
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    // A resumed session that reroutes must KEEP its durable `model`/`provider`
    // pin and record the fallback in the separate effective fields — a failover
    // substitution is temporary, never a durable model change.
    #[tokio::test]
    async fn resumed_session_keeps_pin_and_records_effective_after_reroute() {
        let config_dir = temp_config_dir("failover-resume-resync");

        // Turn 1: explicitly pin the session to deepseek-v4-pro/deepseek with no
        // reroute (a keyless Fake echo mints it; the pin is what matters).
        let runtime = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "deepseek-v4-pro", false),
            Some(provider_env(&[])),
        );
        let (session_id, _, _) = runtime
            .create_session_with_model(
                ".",
                None,
                Some(("deepseek-v4-pro".into(), "deepseek".into())),
            )
            .unwrap();

        // Turn 2: the same session, but now the primary is a degraded deepseek
        // that reroutes to fake-ok. The stored pin must survive; effective must
        // report the fallback.
        let runtime2 = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
            Some(provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")])),
        );
        let res2 = runtime2
            .prompt(
                prompt_req("again", Some(session_id)),
                PromptControl::yolo(false),
            )
            .await;
        assert!(res2.ok, "{}", res2.stderr);
        let detail2 = runtime2.session_detail(session_id).expect("detail");
        assert_eq!(
            detail2.model, "deepseek-v4-pro",
            "a resumed reroute must NOT overwrite the pinned model"
        );
        assert_eq!(detail2.provider, "deepseek");
        assert_eq!(detail2.effective_model.as_deref(), Some("fake-ok"));
        assert_eq!(detail2.effective_provider.as_deref(), Some("fake"));
        assert_eq!(
            detail2.requested_model.as_deref(),
            Some("deepseek-v4-pro"),
            "requested_model must keep the original request"
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    // A second-stage (pre-stream) reroute must preserve the operator's ORIGINAL
    // request: selection-time A→B, then B fails pre-stream and falls to C; the
    // record must still describe A (not B→C).
    #[tokio::test]
    async fn second_reroute_preserves_original_requested_model() {
        let config_dir = temp_config_dir("failover-second-reroute");
        // A = deepseek (degraded, no key). B = claude-opus-4-7 (ready with an
        // OAuth bearer) which then 429s pre-stream. C = fake-ok.
        let env = provider_env(&[
            ("OCEAN_PROVIDER_FALLBACK", "claude-opus-4-7, fake-ok"),
            ("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer"),
        ]);
        let mut runtime = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
            Some(env),
        );
        runtime.test_dispatch_status.insert("claude-code", 429);

        let res = runtime
            .prompt(prompt_req("hello", None), PromptControl::yolo(false))
            .await;
        assert!(res.ok, "second reroute should succeed: {}", res.stderr);
        let detail = runtime
            .session_detail(res.session_id.expect("session id"))
            .expect("session detail");

        // The durable pin is the operator's ORIGINAL requested route (A), while
        // the separate effective fields report what actually answered (C =
        // fake-ok). The pin follows the original request across BOTH reroute
        // stages — selection-time and pre-stream.
        assert_eq!(detail.model, "deepseek-v4-pro");
        assert_eq!(detail.provider, "deepseek");
        assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
        assert_eq!(detail.effective_provider.as_deref(), Some("fake"));
        // F4: the operator asked for deepseek, so the record must keep A — not
        // overwrite it with B (claude-opus-4-7) when B fails pre-stream.
        assert_eq!(detail.requested_model.as_deref(), Some("deepseek-v4-pro"));
        assert_eq!(detail.reroute_reason.as_deref(), Some("rate limited"));

        let _ = std::fs::remove_dir_all(config_dir);
    }

    // (a) REAL execution path: turn 1 is a pre-stream 429 on a credentialed
    // deepseek primary (failover to fake-ok); turn 2 replays exactly what the
    // daemon does next — reads the persisted pin, resolves it through
    // `with_model_id`, and runs the REAL loop (`run_prompt`) with a scripted
    // successful provider. The pin must still be the original deepseek, NOT
    // the fallback — proving a failover never becomes the durable selection.
    #[tokio::test]
    async fn rerouted_real_turn_does_not_pin_the_fallback_for_the_next_turn() {
        let config_dir = temp_config_dir("real-reroute-not-durable");
        let env = provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]);

        // Turn 1: credentialed deepseek primary is READY at selection, enters
        // the real loop, then 429s pre-stream → reroutes to fake-ok.
        let mut runtime = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", true),
            Some(env),
        );
        runtime.test_dispatch_status.insert("deepseek", 429);
        let res = runtime
            .prompt(prompt_req("hello", None), PromptControl::yolo(false))
            .await;
        assert!(res.ok, "{}", res.stderr);
        let session_id = res.session_id.expect("session id");
        let detail = runtime.session_detail(session_id).expect("detail");
        assert_eq!(detail.model, "deepseek-v4-pro");
        assert_eq!(detail.provider, "deepseek");
        assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
        assert_eq!(detail.requested_model.as_deref(), Some("deepseek-v4-pro"));
        assert_eq!(detail.reroute_reason.as_deref(), Some("rate limited"));

        // Turn 2: daemon-equivalent resume. The global model is now fake-ok
        // (if the pin had been lost, this is what would run); the daemon
        // instead resolves the persisted pin and passes it as the turn's
        // model override. A scripted provider completes the REAL loop without
        // network, so this exercises `run_prompt` persistence end to end.
        let mut runtime2 = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(provider_env(&[("OCEAN_DEEPSEEK_API_KEY", "test-secret")])),
        );
        let completion = scripted_assistant("done");
        runtime2.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            rounds: vec![vec![ocean_protocol::AssistantMessageEvent::Done {
                reason: ocean_protocol::StopReason::Stop,
                message: completion,
            }]],
        })));
        let res2 = runtime2
            .prompt(
                prompt_req("again", Some(session_id)),
                PromptControl::yolo(false).with_model_id(Some("deepseek/deepseek-v4-pro".into())),
            )
            .await;
        assert!(res2.ok, "{}", res2.stderr);
        let detail2 = runtime2.session_detail(session_id).expect("detail");
        assert_eq!(
            detail2.model, "deepseek-v4-pro",
            "the next turn must still select the originally pinned model, not the fallback"
        );
        assert_eq!(detail2.provider, "deepseek");
        assert_eq!(detail2.effective_model.as_deref(), Some("deepseek-v4-pro"));
        assert_eq!(detail2.effective_provider.as_deref(), Some("deepseek"));
        assert_eq!(detail2.requested_model, None);
        assert_eq!(detail2.reroute_reason, None);

        let _ = std::fs::remove_dir_all(config_dir);
    }

    // (a2) REAL selection path: a SELECTION-TIME reroute CREATES the session
    // (primary keyless/degraded before the turn starts). Once the primary is
    // healthy again, the NEXT turn must re-select the PRIMARY model+provider,
    // resolved exactly as the daemon does: `session_model_config_optional` →
    // `is_session_pinned` filter → `model_spec()` override. If the creation
    // pin had been minted from the fallback (fake-ok), `is_session_pinned`
    // would be false and the daemon would run the global fake-ok forever.
    #[tokio::test]
    async fn selection_reroute_created_session_reselects_primary_next_turn() {
        let config_dir = temp_config_dir("selection-reroute-creation-reselect");

        // Turn 1: keyless deepseek primary is DEGRADED at selection → the turn
        // reroutes to fake-ok and CREATES the session on the fallback.
        let env = provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]);
        let runtime = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
            Some(env),
        );
        let res = runtime
            .prompt(prompt_req("hello", None), PromptControl::yolo(false))
            .await;
        assert!(res.ok, "{}", res.stderr);
        let session_id = res.session_id.expect("session id");

        // The creation pin is the REQUESTED route, not the substitute that ran.
        let detail = runtime.session_detail(session_id).expect("detail");
        assert_eq!(detail.model, "deepseek-v4-pro");
        assert_eq!(detail.provider, "deepseek");
        assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
        assert_eq!(detail.effective_provider.as_deref(), Some("fake"));

        // Turn 2: the primary is HEALTHY again (env credential); the daemon's
        // global selection is now fake-ok — exactly what would run forever if
        // the pin had been minted from the fallback. Resolve the turn's model
        // through the real daemon selection path.
        let env2 = provider_env(&[("DEEPSEEK_API_KEY", "hermetic-test-key")]);
        let mut runtime2 = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(env2),
        );
        let (_global_provider, global_model) = runtime2.current_model();
        assert_eq!(global_model, "fake-ok");
        let config = runtime2
            .session_model_config_optional(session_id)
            .expect("session config read")
            .expect("session exists");
        assert!(
            config.is_session_pinned(&global_model),
            "the requested-route creation pin must read as a pin (revision-zero \
             model-difference fallback): model={} global={}",
            config.model,
            global_model
        );
        let override_spec = config.model_spec();
        assert_eq!(override_spec, "deepseek/deepseek-v4-pro");

        // A scripted provider completes the REAL loop on the recovered primary
        // without network.
        let completion = scripted_assistant("done");
        runtime2.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            rounds: vec![vec![ocean_protocol::AssistantMessageEvent::Done {
                reason: ocean_protocol::StopReason::Stop,
                message: completion,
            }]],
        })));
        let res2 = runtime2
            .prompt(
                prompt_req("again", Some(session_id)),
                PromptControl::yolo(false).with_model_id(Some(override_spec)),
            )
            .await;
        assert!(res2.ok, "{}", res2.stderr);
        let detail2 = runtime2.session_detail(session_id).expect("detail");
        assert_eq!(
            detail2.model, "deepseek-v4-pro",
            "the next turn must keep the requested-route pin"
        );
        assert_eq!(detail2.provider, "deepseek");
        assert_eq!(
            detail2.effective_model.as_deref(),
            Some("deepseek-v4-pro"),
            "the next turn must RUN on the recovered primary, not the global fallback"
        );
        assert_eq!(detail2.effective_provider.as_deref(), Some("deepseek"));
        assert_eq!(detail2.requested_model, None);
        assert_eq!(detail2.reroute_reason, None);

        let _ = std::fs::remove_dir_all(config_dir);
    }

    // (a3) REAL selection path, pre-stream site: a credentialed primary 429s
    // pre-stream on the turn that CREATES the session (failover to fake-ok).
    // The next turn must re-select the PRIMARY through the same daemon path
    // (`is_session_pinned` → `model_spec`), proving the pre-stream reroute
    // site's creation pin is also the requested route.
    #[tokio::test]
    async fn pre_stream_reroute_created_session_reselects_primary_next_turn() {
        let config_dir = temp_config_dir("prestream-reroute-creation-reselect");

        // Turn 1: credentialed deepseek primary is READY at selection, enters
        // the real loop, then 429s pre-stream → reroutes to fake-ok.
        let env = provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]);
        let mut runtime = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", true),
            Some(env),
        );
        runtime.test_dispatch_status.insert("deepseek", 429);
        let res = runtime
            .prompt(prompt_req("hello", None), PromptControl::yolo(false))
            .await;
        assert!(res.ok, "{}", res.stderr);
        let session_id = res.session_id.expect("session id");

        // The creation pin is the REQUESTED route even though the reroute was
        // decided pre-stream, after the session was first persisted.
        let detail = runtime.session_detail(session_id).expect("detail");
        assert_eq!(detail.model, "deepseek-v4-pro");
        assert_eq!(detail.provider, "deepseek");
        assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
        assert_eq!(detail.reroute_reason.as_deref(), Some("rate limited"));

        // Turn 2: primary healthy again (env credential), global selection
        // fake-ok; resolve the override through the daemon selection path.
        let env2 = provider_env(&[("DEEPSEEK_API_KEY", "hermetic-test-key")]);
        let mut runtime2 = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(env2),
        );
        let (_global_provider, global_model) = runtime2.current_model();
        assert_eq!(global_model, "fake-ok");
        let config = runtime2
            .session_model_config_optional(session_id)
            .expect("session config read")
            .expect("session exists");
        assert!(
            config.is_session_pinned(&global_model),
            "the pre-stream reroute's creation pin must read as a pin: model={} global={}",
            config.model,
            global_model
        );
        assert_eq!(config.model_spec(), "deepseek/deepseek-v4-pro");

        let completion = scripted_assistant("done");
        runtime2.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            rounds: vec![vec![ocean_protocol::AssistantMessageEvent::Done {
                reason: ocean_protocol::StopReason::Stop,
                message: completion,
            }]],
        })));
        let res2 = runtime2
            .prompt(
                prompt_req("again", Some(session_id)),
                PromptControl::yolo(false).with_model_id(Some(config.model_spec())),
            )
            .await;
        assert!(res2.ok, "{}", res2.stderr);
        let detail2 = runtime2.session_detail(session_id).expect("detail");
        assert_eq!(detail2.model, "deepseek-v4-pro");
        assert_eq!(detail2.provider, "deepseek");
        assert_eq!(
            detail2.effective_model.as_deref(),
            Some("deepseek-v4-pro"),
            "the next turn must RUN on the recovered primary, not the fallback"
        );
        assert_eq!(detail2.effective_provider.as_deref(), Some("deepseek"));
        assert_eq!(detail2.requested_model, None);
        assert_eq!(detail2.reroute_reason, None);

        let _ = std::fs::remove_dir_all(config_dir);
    }

    // (b) REAL execution path: an ordinary turn on a keyless `fake-tool` session
    // pinned to claude-code/claude-opus-5-5 must NOT rewrite the OAuth provider
    // pin. `run_prompt` sees a protocol Anthropic model (`provider: "anthropic"`)
    // but the durable pin stays `claude-code`.
    #[tokio::test]
    async fn ordinary_claude_code_real_turn_keeps_oauth_provider_pin() {
        let config_dir = temp_config_dir("claude-code-pin-survives-real-turn");
        // Its own env, never the process env: Claude Code routes are re-read
        // from the turn's env, so the primary's credential must be in it.
        let runtime = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::ClaudeCode, "claude-opus-5-5", true),
            Some(provider_env(&[("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer")])),
        );

        let session_id = runtime
            .create_session_with_model(
                ".",
                None,
                Some(("claude-opus-5-5".into(), "claude-code".into())),
            )
            .unwrap()
            .0;

        // An ordinary turn with no reroute runs the real loop (scripted
        // successful completion via the injected ScriptedTurnProvider), and must
        // preserve the OAuth route pin.
        let mut runtime = runtime;
        let mut completion = scripted_assistant("");
        completion.model = "anthropic".into();
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            rounds: vec![vec![ocean_protocol::AssistantMessageEvent::Done {
                reason: ocean_protocol::StopReason::Stop,
                message: completion.clone(),
            }]],
        })));

        let res = runtime
            .prompt(
                prompt_req("hello", Some(session_id)),
                PromptControl::yolo(false),
            )
            .await;
        assert!(res.ok, "{}", res.stderr);
        let detail = runtime.session_detail(session_id).expect("detail");

        assert_eq!(detail.provider, "claude-code");
        assert_eq!(detail.model, "claude-opus-5-5");
        // effective_provider records the ROUTE that ran (claude-code), not the
        // wire/protocol provider of the model (anthropic) — OAuth routes stay
        // distinguishable in the report.
        assert_eq!(detail.effective_provider.as_deref(), Some("claude-code"));
        assert_eq!(detail.effective_model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(detail.requested_model, None);
        assert_eq!(detail.reroute_reason, None);

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[tokio::test]
    async fn account_pool_revoked_codex_login_completes_turn_on_backup() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        let dir = tempfile::tempdir().unwrap();
        let auth_file = dir.path().join("auth.json");
        std::fs::write(
            &auth_file,
            r#"{"openai-codex":{"type":"oauth","access":"fixture-revoked-codex"},
                "openai-codex#2":{"type":"oauth","access":"fixture-working-codex"}}"#,
        )
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let mut env = provider_env(&[
            ("OCEAN_MODEL", "openai-codex/gpt-6-astra"),
            (ocean_providers::ENV_CODEX_BASE_URL, &base_url),
        ]);
        env.auth_file = Some(auth_file);
        let initial = resolve_provider_config(&env).unwrap();
        let runtime = runtime_with_env(dir.path().to_path_buf(), initial, Some(env.clone()));
        let server = async move {
            let mut logins = Vec::new();
            for _ in 0..3 {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                let mut length = 0;
                let mut revoked = false;
                loop {
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let line = line.to_ascii_lowercase();
                    if let Some(value) = line.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if let Some(value) = line.strip_prefix("authorization:") {
                        revoked = value.trim() == "bearer fixture-revoked-codex";
                        assert!(revoked || value.trim() == "bearer fixture-working-codex");
                    }
                }
                reader.read_exact(&mut vec![0; length]).await.unwrap();
                logins.push(revoked);
                let (status, content_type, body) = if revoked {
                    (
                        "401 Unauthorized",
                        "application/json",
                        r#"{"error":{"code":"token_revoked"}}"#,
                    )
                } else {
                    ("200 OK", "text/event-stream", concat!(
                        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"backup served\"}\n\n",
                        "data: {\"type\":\"response.completed\",\"response\":{}}\n\n",
                    ))
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                );
                reader.get_mut().write_all(reply.as_bytes()).await.unwrap();
            }
            logins
        };
        let turns = async {
            let (event_tx, mut event_rx) = mpsc::unbounded_channel();
            let first = runtime
                .prompt(
                    prompt_req("first", None),
                    PromptControl::yolo(false).with_event_sink(event_tx),
                )
                .await;
            assert!(first.ok);
            assert!(first.stdout.contains("backup served"));
            assert!(
                std::iter::from_fn(|| event_rx.try_recv().ok()).any(|event| matches!(
                    event,
                    AgentEvent::AccountSwitched { from, to, reason, resets_in_secs: None, .. }
                        if from == "main" && to == "2" && reason == "login rejected"
                ))
            );

            let provider = ProviderId::OpenAiCodex;
            let accounts = ocean_providers::provider_accounts(&env, &provider);
            assert!(account_is_rejected(provider.as_str(), &accounts[0]));
            assert!(!account_is_rejected(provider.as_str(), &accounts[1]));

            let second = runtime
                .prompt(prompt_req("second", None), PromptControl::yolo(false))
                .await;
            assert!(second.ok);
        };
        let (logins, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(server, turns)
        })
        .await
        .unwrap();
        assert_eq!(logins, [true, false, false]);
    }

    #[tokio::test]
    async fn borrowed_claude_login_refresh_serves_turn_without_reroute() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let dir = tempfile::tempdir().unwrap();
        let cli_dir = dir.path().join(".claude");
        std::fs::create_dir(&cli_dir).unwrap();
        let cli_path = cli_dir.join(".credentials.json");
        std::fs::write(&cli_path, r#"{"claudeAiOauth":{"accessToken":"expired","refreshToken":"valid-refresh","expiresAt":1,"scopes":["user:inference"]}}"#).unwrap();
        let auth = dir.path().join("auth.json");
        let ocean_auth = r#"{"deepseek":{"api_key":"synthetic"}}"#;
        std::fs::write(&auth, ocean_auth).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/oauth/token", listener.local_addr().unwrap());
        let (issued, received) = tokio::sync::oneshot::channel();
        let (release, respond) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).await.unwrap();
            let grant: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(grant["refresh_token"], "valid-refresh");
            issued.send(()).unwrap();
            respond.await.unwrap();
            let body = r#"{"access_token":"renewed","refresh_token":"rotated","expires_in":3600}"#;
            reader.get_mut().write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}", body.len(), body).as_bytes()).await.unwrap();
        });
        let mut env = provider_env(&[
            ("HOME", dir.path().to_str().unwrap()),
            ("OCEAN_OAUTH_ANTHROPIC_TOKEN_URL", &endpoint),
            ("OCEAN_PROVIDER_FALLBACK", "gpt-6-astra,claude-sonnet-5-5"),
            ("OCEAN_MODEL", "claude-code/claude-sonnet-5-5"),
        ]);
        env.auth_file = Some(auth.clone());
        let codex = dir.path().join("codex-auth.json");
        std::fs::write(&codex, r#"{"tokens":{"access_token":"fallback-ready"}}"#).unwrap();
        env.codex_auth_file = Some(codex);
        let initial = resolve_provider_config(&env).unwrap();
        assert!(initial.credential.is_none());
        let mut runtime = runtime_with_env(dir.path().to_path_buf(), initial, Some(env.clone()));
        let captured = Arc::new(CapturingCompactProvider::default());
        runtime.test_turn_provider = Some(TestCompactProvider(captured.clone()));
        let waiter = tokio::spawn(oauth_refresh::ensure_native_claude_fresh(env.clone()));
        received.await.unwrap(); // Issuer consumed the rotating refresh token.
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        // A ready Codex turn must finish while Claude's issuer is still stalled.
        let mut control = PromptControl::yolo(false);
        control.model_id = Some("openai-codex/gpt-6-astra".into());
        let unrelated = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            runtime.prompt(prompt_req("unrelated", None), control),
        )
        .await
        .unwrap();
        assert!(unrelated.ok, "{}", unrelated.stderr);
        let local = ocean_providers::ModelSelection {
            provider: ProviderId::Ollama,
            model: "local".into(),
            base_url: "http://127.0.0.1:11434".into(),
            context_window: 8192,
            max_output_tokens: 1024,
        };
        assert!(!ocean_providers::has_claude_fallback(&env, &local));
        release.send(()).unwrap();
        let (response, ()) = tokio::join!(
            runtime.prompt(prompt_req("hello", None), PromptControl::yolo(false)),
            oauth_refresh::ensure_native_claude_fresh(env.clone()),
        );
        assert!(response.ok, "{}", response.stderr);
        let detail = runtime
            .session_detail(response.session_id.unwrap())
            .unwrap();
        assert_eq!(detail.effective_provider.as_deref(), Some("claude-code"));
        assert!(detail.reroute_reason.is_none());
        let capture = captured.request.lock().unwrap().clone().unwrap();
        assert_eq!(capture.0.provider, "anthropic");
        assert_eq!(capture.0.id, "claude-sonnet-5-5");
        assert_eq!(capture.2.api_key.as_deref(), Some("renewed"));
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&cli_path).unwrap()).unwrap();
        assert_eq!(persisted["claudeAiOauth"]["refreshToken"], "rotated");
        assert_eq!(std::fs::read_to_string(auth).unwrap(), ocean_auth);
        server.await.unwrap();
        // A subsequent pass uses the renewed login without another exchange.
        oauth_refresh::ensure_native_claude_fresh(env).await;
    }

    // (c) SELECTION-TIME reroute with the SAME model id on a DIFFERENT provider
    // (claude-code/claude-opus-5-5 → anthropic/claude-opus-5-5). Model-id-only
    // comparison missed this class entirely: no reroute recorded, no event, and
    // the creation pin fell to the ordinary constructor (protocol provider
    // "anthropic"). Detection must use the (provider, model) ROUTE pair, and
    // because the event's requested/effective model strings would be identical,
    // they are provider-qualified so the event still says something.
    #[tokio::test]
    async fn same_model_cross_provider_reroute_is_recorded_and_pins_requested_route() {
        let config_dir = temp_config_dir("same-model-cross-provider-reroute");

        // Keyless claude-code primary → DEGRADED at selection; the only fallback
        // is the SAME model id through the direct anthropic API route (ready
        // via ANTHROPIC_API_KEY). `provider/model` split aliases are valid
        // OCEAN_PROVIDER_FALLBACK entries, so this is pure configuration.
        let env = provider_env(&[
            ("OCEAN_PROVIDER_FALLBACK", "anthropic/claude-opus-5-5"),
            ("ANTHROPIC_API_KEY", "hermetic-test-key"),
        ]);
        let mut runtime = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::ClaudeCode, "claude-opus-5-5", false),
            Some(env),
        );

        // The fallback runs the REAL loop; a scripted provider completes it
        // without network.
        let mut completion = scripted_assistant("done");
        completion.model = "anthropic".into();
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            rounds: vec![vec![ocean_protocol::AssistantMessageEvent::Done {
                reason: ocean_protocol::StopReason::Stop,
                message: completion,
            }]],
        })));

        // Capture the event stream so the ModelRerouted emission is asserted,
        // not just inferred from the session record.
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let res = runtime
            .prompt(
                prompt_req("hello", None),
                PromptControl::yolo(false).with_event_sink(event_tx),
            )
            .await;
        assert!(
            res.ok,
            "same-model rerouted turn should succeed: {}",
            res.stderr
        );
        let session_id = res.session_id.expect("session id");
        let detail = runtime.session_detail(session_id).expect("session detail");

        // The reroute IS a reroute even though the model id is unchanged: the
        // requested route (claude-code) differs from the route that ran
        // (anthropic). The record must show requested model + fixed reason
        // class, and the creation pin must be the REQUESTED route.
        assert_eq!(
            detail.requested_model.as_deref(),
            Some("claude-opus-5-5"),
            "a same-model cross-provider reroute must record requested_model"
        );
        assert_eq!(
            detail.reroute_reason.as_deref(),
            Some("provider degraded at selection (missing credential or not ready)"),
            "the reroute reason must be the fixed selection-time class"
        );
        assert_eq!(detail.model, "claude-opus-5-5");
        assert_eq!(
            detail.provider, "claude-code",
            "the creation pin must be the REQUESTED route's provider, not the fallback's"
        );
        assert_eq!(detail.effective_model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(detail.effective_provider.as_deref(), Some("anthropic"));

        // The event must have fired, with provider-qualified strings — a bare
        // "claude-opus-5-5 → claude-opus-5-5" would read as a no-op.
        let mut reroute: Option<(String, String)> = None;
        while let Ok(event) = event_rx.try_recv() {
            if let AgentEvent::ModelRerouted {
                requested,
                effective,
                ..
            } = event
            {
                reroute = Some((requested, effective));
            }
        }
        let (requested, effective) = reroute.expect("a ModelRerouted event must be emitted");
        assert_eq!(requested, "claude-code/claude-opus-5-5");
        assert_eq!(effective, "anthropic/claude-opus-5-5");

        let _ = std::fs::remove_dir_all(config_dir);
    }

    // (d) PRE-STREAM reroute on the turn that CREATES a session whose primary
    // is a claude-code OAuth route. The accepted-user checkpoint persists the
    // session BEFORE the provider call, so the ordinary constructor decides the
    // pin — and it used to store the wire model's PROTOCOL provider
    // ("anthropic") instead of the ROUTE ("claude-code"). The next turn's
    // daemon-equivalent selection must then resolve the claude-code route.
    #[tokio::test]
    async fn claude_code_pre_stream_failover_creates_session_with_route_pin() {
        let config_dir = temp_config_dir("claude-code-prestream-creation-route");

        // Turn 1: credentialed claude-code primary is READY at selection,
        // enters the real loop, persists the accepted-user checkpoint, then
        // 429s pre-stream → reroutes to fake-ok.
        // Claude Code routes are re-read from the turn's env, so the primary's
        // credential must be in it for the primary to be ready at selection.
        let env = provider_env(&[
            ("OCEAN_PROVIDER_FALLBACK", "fake-ok"),
            ("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer"),
        ]);
        let mut runtime = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::ClaudeCode, "claude-opus-5-5", true),
            Some(env),
        );
        runtime.test_dispatch_status.insert("claude-code", 429);
        let res = runtime
            .prompt(prompt_req("hello", None), PromptControl::yolo(false))
            .await;
        assert!(
            res.ok,
            "pre-stream rerouted turn should succeed: {}",
            res.stderr
        );
        let session_id = res.session_id.expect("session id");

        // The pin the checkpoint wrote is the ROUTE the operator selected
        // (claude-code), not the wire model's protocol provider (anthropic).
        let detail = runtime.session_detail(session_id).expect("detail");
        assert_eq!(detail.model, "claude-opus-5-5");
        assert_eq!(
            detail.provider, "claude-code",
            "ordinary creation must pin the selection ROUTE, not the protocol provider"
        );
        assert_eq!(detail.requested_model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(detail.reroute_reason.as_deref(), Some("rate limited"));
        assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
        assert_eq!(detail.effective_provider.as_deref(), Some("fake"));

        // Turn 2: the claude-code credential is healthy again and the daemon's
        // global selection is fake-ok — exactly what would run forever if the
        // pin were wrong or absent. Resolve the turn's model exactly as the
        // daemon does: session_model_config_optional → is_session_pinned →
        // model_spec() override.
        let env2 = provider_env(&[("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer")]);
        let mut runtime2 = runtime_with_env(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(env2),
        );
        let (_global_provider, global_model) = runtime2.current_model();
        assert_eq!(global_model, "fake-ok");
        let config = runtime2
            .session_model_config_optional(session_id)
            .expect("session config read")
            .expect("session exists");
        assert!(
            config.is_session_pinned(&global_model),
            "the route pin must read as a pin: model={} global={}",
            config.model,
            global_model
        );
        assert_eq!(
            config.model_spec(),
            "claude-code/claude-opus-5-5",
            "the pin must resolve through the claude-code route, not anthropic"
        );

        // A scripted provider completes the REAL loop on the recovered route
        // without network.
        let mut completion = scripted_assistant("done");
        completion.model = "anthropic".into();
        runtime2.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
            calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            rounds: vec![vec![ocean_protocol::AssistantMessageEvent::Done {
                reason: ocean_protocol::StopReason::Stop,
                message: completion,
            }]],
        })));
        let res2 = runtime2
            .prompt(
                prompt_req("again", Some(session_id)),
                PromptControl::yolo(false).with_model_id(Some(config.model_spec())),
            )
            .await;
        assert!(
            res2.ok,
            "next turn on the recovered route should succeed: {}",
            res2.stderr
        );
        let detail2 = runtime2.session_detail(session_id).expect("detail");
        assert_eq!(detail2.model, "claude-opus-5-5");
        assert_eq!(detail2.provider, "claude-code");
        assert_eq!(
            detail2.effective_provider.as_deref(),
            Some("claude-code"),
            "the next turn must RUN on the claude-code route the pin resolved"
        );
        assert_eq!(detail2.effective_model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(detail2.requested_model, None);
        assert_eq!(detail2.reroute_reason, None);

        let _ = std::fs::remove_dir_all(config_dir);
    }

    // OCEAN-36 / Codex: the per-turn readiness preflight must evaluate the
    // EFFECTIVE turn state, not a fixed global one. This is the unit the fix
    // hinges on — `prompt()` now resolves the override first and feeds the
    // resulting state to `preflight_error_for`, so a turn pinned to a ready
    // model is no longer rejected because some *other* (global) model is
    // degraded, and a degraded override is still caught.
    #[test]
    fn preflight_error_for_evaluates_the_given_state_not_a_global_one() {
        // A ready state (credential present) preflights clean...
        let ready = state_from_provider_config(provider_config(
            ProviderId::DeepSeek,
            "deepseek-v4-pro",
            true,
        ))
        .unwrap();
        assert!(
            AgentRuntime::preflight_error_for(&ready).is_none(),
            "a credentialed state must pass preflight"
        );

        // ...while a degraded state (no credential) is reported against ITS own
        // provider/model, regardless of any global selection.
        let degraded = state_from_provider_config(provider_config(
            ProviderId::DeepSeek,
            "deepseek-v4-pro",
            false,
        ))
        .unwrap();
        let err = AgentRuntime::preflight_error_for(&degraded)
            .expect("an uncredentialed state must fail preflight");
        assert!(err.contains("deepseek"));
        assert!(err.contains("deepseek-v4-pro"));
    }

    // ---- Provider failover wiring (OCEAN-275) -----------------------------

    /// Build a `ProviderEnv` from key/value pairs for deterministic failover
    /// tests (no process-env mutation).
    fn provider_env(vars: &[(&str, &str)]) -> ProviderEnv {
        ProviderEnv {
            vars: vars
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            ..Default::default()
        }
    }

    // A READY primary passes straight through selection-time failover untouched —
    // failover must never perturb the happy path.
    #[test]
    fn selection_failover_passes_a_ready_primary_through_unchanged() {
        let ready = state_from_provider_config(provider_config(
            ProviderId::DeepSeek,
            "deepseek-v4-pro",
            true,
        ))
        .unwrap();
        let env = provider_env(&[("ANTHROPIC_API_KEY", "sk-ant")]);
        let out = AgentRuntime::resolve_turn_state_with_failover(
            ready.clone(),
            &env,
            &ProviderRefusalQuarantine::default(),
            Instant::now(),
            &PromptControl::yolo(false),
            ".",
        )
        .expect("ready primary must resolve");
        assert_eq!(
            out.provider_config.selection.provider,
            ProviderId::DeepSeek,
            "a ready primary must not be rerouted"
        );
        assert_eq!(out.provider_config.selection.model, "deepseek-v4-pro");
    }

    // A DEGRADED primary (no credential) with a ready alternate in the env routes
    // the turn to that alternate. This is the core OCEAN-275 behavior at the
    // agent-wiring level: degraded → routed to a ready provider, not failed.
    #[test]
    fn selection_failover_routes_degraded_primary_to_ready_alternate() {
        // Primary deepseek has no credential here (degraded), but a Claude Code
        // OAuth bearer is present — the default fallback order leads with
        // claude-sonnet-5 (now ProviderId::ClaudeCode).
        let degraded = state_from_provider_config(provider_config(
            ProviderId::DeepSeek,
            "deepseek-v4-pro",
            false,
        ))
        .unwrap();
        let env = provider_env(&[("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer")]);
        let out = AgentRuntime::resolve_turn_state_with_failover(
            degraded,
            &env,
            &ProviderRefusalQuarantine::default(),
            Instant::now(),
            &PromptControl::yolo(false),
            ".",
        )
        .expect("a ready alternate must be selected");
        assert_eq!(
            out.provider_config.selection.provider,
            ProviderId::ClaudeCode,
            "degraded primary must route to the ready claude-code alternate"
        );
        assert!(
            AgentRuntime::preflight_error_for(&out).is_none(),
            "the chosen alternate must itself be ready"
        );
    }

    // A degraded primary with NO ready alternate anywhere yields a clear
    // "all providers degraded" error — never a silent hang or a bare
    // single-provider message.
    #[test]
    fn selection_failover_errors_clearly_when_all_providers_degraded() {
        let degraded = state_from_provider_config(provider_config(
            ProviderId::DeepSeek,
            "deepseek-v4-pro",
            false,
        ))
        .unwrap();
        // No credentials for any alternate.
        let env = provider_env(&[]);
        let err = AgentRuntime::resolve_turn_state_with_failover(
            degraded,
            &env,
            &ProviderRefusalQuarantine::default(),
            Instant::now(),
            &PromptControl::yolo(false),
            ".",
        )
        .expect_err("no ready provider anywhere must be an error");
        assert!(
            err.contains("all providers degraded"),
            "error must name the all-degraded condition, got: {err}"
        );
        // It also names the override knob so the operator knows the lever.
        assert!(err.contains(ocean_providers::ENV_PROVIDER_FALLBACK));
    }

    // The env override steers WHICH alternate selection-time failover picks.
    #[test]
    fn selection_failover_honors_env_override_order() {
        let degraded = state_from_provider_config(provider_config(
            ProviderId::Google,
            "gemini-2.0-flash",
            false,
        ))
        .unwrap();
        // Both deepseek and anthropic are credentialed; override puts deepseek
        // first, so it must win over the default anthropic-first order.
        let env = provider_env(&[
            (
                "OCEAN_PROVIDER_FALLBACK",
                "deepseek-v4-pro, claude-opus-4-7",
            ),
            ("ANTHROPIC_API_KEY", "sk-ant"),
            ("OCEAN_DEEPSEEK_API_KEY", "ds-secret"),
        ]);
        let out = AgentRuntime::resolve_turn_state_with_failover(
            degraded,
            &env,
            &ProviderRefusalQuarantine::default(),
            Instant::now(),
            &PromptControl::yolo(false),
            ".",
        )
        .unwrap();
        assert_eq!(out.provider_config.selection.provider, ProviderId::DeepSeek);
    }

    fn provider_refusal_error(status: u16) -> anyhow::Error {
        TurnFailure {
            stdout: String::new(),
            stderr: String::new(),
            streamed_output: false,
            usage: TokenUsage::default(),
            model_rounds: 0,
            error: anyhow::Error::new(AgentError::Provider(ocean_protocol::Error::ProviderError {
                status,
                body: "synthetic refusal".into(),
            })),
        }
        .into()
    }

    #[test]
    fn provider_refusal_classification_preserves_wrapped_status_and_ignores_other_errors() {
        for status in [401, 403] {
            assert_eq!(
                auth_rejection_status(&provider_refusal_error(status)),
                Some(status)
            );
            assert_eq!(
                auth_rejection_status(&unwrap_turn_failure(provider_refusal_error(status))),
                Some(status)
            );
            let exhausted = anyhow::Error::new(AgentError::Provider(
                ocean_protocol::Error::RetryExhausted {
                    attempts: 3,
                    retry_after: None,
                    source: Box::new(ocean_protocol::Error::ProviderError {
                        status,
                        body: "synthetic refusal".into(),
                    }),
                },
            ));
            assert_eq!(auth_rejection_status(&exhausted), Some(status));
        }
        for status in [400, 404, 422, 429, 500, 503] {
            assert_eq!(auth_rejection_status(&provider_refusal_error(status)), None);
        }
        for error in [AgentError::Timeout { secs: 300 }, AgentError::Cancelled] {
            assert_eq!(auth_rejection_status(&anyhow::Error::new(error)), None);
        }
        assert_eq!(
            auth_rejection_status(&anyhow::anyhow!("synthetic session failure")),
            None
        );
    }

    #[test]
    fn provider_refusal_exact_expiry_clone_sharing_and_runtime_isolation() {
        let runtime = runtime_with_env(
            temp_config_dir("refusal-isolation-a"),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(provider_env(&[])),
        );
        let other = runtime_with_env(
            temp_config_dir("refusal-isolation-b"),
            provider_config(ProviderId::Fake, "fake-ok", false),
            Some(provider_env(&[])),
        );
        let now = Instant::now();
        runtime
            .provider_quarantine
            .note_auth_rejected(&ProviderId::ClaudeCode, now);
        let cloned = runtime.clone();
        assert!(cloned
            .provider_quarantine
            .is_quarantined(&ProviderId::ClaudeCode, now));
        assert!(!other
            .provider_quarantine
            .is_quarantined(&ProviderId::ClaudeCode, now));
        assert!(runtime.provider_quarantine.is_quarantined(
            &ProviderId::ClaudeCode,
            now + PROVIDER_REFUSAL_TTL - std::time::Duration::from_nanos(1)
        ));
        assert!(!runtime
            .provider_quarantine
            .is_quarantined(&ProviderId::ClaudeCode, now + PROVIDER_REFUSAL_TTL));
        runtime
            .provider_quarantine
            .note_auth_rejected(&ProviderId::ClaudeCode, now + PROVIDER_REFUSAL_TTL);
        assert!(runtime
            .provider_quarantine
            .is_quarantined(&ProviderId::ClaudeCode, now + PROVIDER_REFUSAL_TTL));
        cloned.provider_quarantine.clear(&ProviderId::ClaudeCode);
        assert!(!runtime
            .provider_quarantine
            .is_quarantined(&ProviderId::ClaudeCode, now + PROVIDER_REFUSAL_TTL));
    }

    #[test]
    fn provider_refusal_selection_filters_until_expiry_but_preserves_explicit_primary() {
        let env = provider_env(&[
            ("OCEAN_PROVIDER_FALLBACK", "claude-fable-5-1, fake-ok"),
            ("CLAUDE_CODE_ACCESS_TOKEN", "synthetic-bearer"),
        ]);
        let quarantine = ProviderRefusalQuarantine::default();
        let now = Instant::now();
        quarantine.note_auth_rejected(&ProviderId::ClaudeCode, now);
        let degraded = state_from_provider_config(provider_config(
            ProviderId::DeepSeek,
            "deepseek-v4-pro",
            false,
        ))
        .unwrap();
        let selected = AgentRuntime::resolve_turn_state_with_failover(
            degraded.clone(),
            &env,
            &quarantine,
            now,
            &PromptControl::yolo(false),
            ".",
        )
        .unwrap();
        assert_eq!(
            selected.provider_config.selection.provider,
            ProviderId::Fake
        );
        let expired = AgentRuntime::resolve_turn_state_with_failover(
            degraded,
            &env,
            &quarantine,
            now + PROVIDER_REFUSAL_TTL,
            &PromptControl::yolo(false),
            ".",
        )
        .unwrap();
        assert_eq!(
            expired.provider_config.selection.provider,
            ProviderId::ClaudeCode
        );
        let ready = state_from_provider_config(provider_config(
            ProviderId::ClaudeCode,
            "claude-fable-5-1",
            true,
        ))
        .unwrap();
        let explicit = AgentRuntime::resolve_turn_state_with_failover(
            ready,
            &env,
            &quarantine,
            now,
            &PromptControl::yolo(false),
            ".",
        )
        .unwrap();
        assert_eq!(
            explicit.provider_config.selection.provider,
            ProviderId::ClaudeCode
        );

        quarantine.note_auth_rejected(&ProviderId::Fake, now);
        let degraded = state_from_provider_config(provider_config(
            ProviderId::DeepSeek,
            "deepseek-v4-pro",
            false,
        ))
        .unwrap();
        let error = AgentRuntime::resolve_turn_state_with_failover(
            degraded,
            &env,
            &quarantine,
            now,
            &PromptControl::yolo(false),
            ".",
        )
        .unwrap_err();
        assert!(error.contains("all providers degraded"));
        assert!(error.contains(ocean_providers::ENV_PROVIDER_FALLBACK));
    }

    fn provider_refusal_runtime(name: &str, env: ProviderEnv) -> AgentRuntime {
        let mut runtime = runtime_with_env(
            temp_config_dir(name),
            provider_config(ProviderId::Google, "gemini-2.0-flash", true),
            Some(env),
        );
        std::fs::create_dir_all(runtime.config_dir.join("workspace")).unwrap();
        runtime.test_provider_now = Some(Instant::now());
        runtime
    }

    fn provider_refusal_prompt(runtime: &AgentRuntime) -> PromptRequest {
        PromptRequest {
            prompt: "synthetic provider sequence".into(),
            images: None,
            request_id: None,
            session_id: Some(SessionId::new_v4()),
            create_if_missing: true,
            max_turns: None,
            yolo: false,
            cwd: runtime
                .config_dir
                .join("workspace")
                .to_str()
                .unwrap()
                .into(),
            project_id: None,
            client_type: None,
            decision_token: None,
        }
    }

    /// A native CLI can have changed files before it reports a spent account.
    /// Its launch counts as output, so the turn stays on that provider.
    #[tokio::test]
    async fn a_spent_native_cli_does_not_fail_over_after_its_launch() {
        struct SpentCli {
            error: &'static str,
            launched: bool,
        }
        #[async_trait]
        impl ocean_protocol::Provider for SpentCli {
            async fn stream(
                &self,
                _model: &ocean_protocol::Model,
                _ctx: &ocean_protocol::Context,
                _options: &ocean_protocol::StreamOptions,
            ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
                let error = ocean_protocol::Error::Other(self.error.into());
                if !self.launched {
                    return Err(error);
                }
                Ok(Box::pin(futures::stream::iter(vec![
                    Ok(ocean_protocol::AssistantMessageEvent::NativeToolStart {
                        id: "native-cli".into(),
                        name: "delegation".into(),
                        arguments: serde_json::json!({}),
                    }),
                    Err(error),
                ])))
            }
        }

        for error in [
            "native CLI usage balance exhausted (status 402 Payment Required)",
            "antigravity quota exhausted; resets in 4h",
        ] {
            for (launched, attempts) in [(false, 2), (true, 1)] {
                let mut runtime = provider_refusal_runtime(
                    "spent-native-cli",
                    provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]),
                );
                runtime.test_turn_provider =
                    Some(TestCompactProvider(Arc::new(SpentCli { error, launched })));
                let result = runtime
                    .prompt(
                        provider_refusal_prompt(&runtime),
                        PromptControl::yolo(false),
                    )
                    .await;
                assert_eq!(result.ok, !launched, "{}", result.stderr);
                assert_eq!(
                    runtime.test_dispatch_attempts.lock().unwrap().len(),
                    attempts,
                    "{error}"
                );
                std::fs::remove_dir_all(&runtime.config_dir).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn provider_refusal_primary_dispatch_is_excluded_from_later_availability_fallback() {
        for status in [401, 403] {
            let mut runtime = provider_refusal_runtime(
                "refusal-primary",
                provider_env(&[
                    ("OCEAN_PROVIDER_FALLBACK", "gemini-2.0-flash, fake-ok"),
                    ("GOOGLE_API_KEY", "synthetic-key"),
                ]),
            );
            runtime
                .test_dispatch_status
                .insert(ProviderId::Google.as_str(), status);
            let refused = runtime
                .prompt(
                    provider_refusal_prompt(&runtime),
                    PromptControl::yolo(false).without_tools(),
                )
                .await;
            assert!(!refused.ok);
            assert!(refused.stderr.contains(&format!("status {status}")));
            assert_eq!(
                *runtime.test_dispatch_attempts.lock().unwrap(),
                [ProviderId::Google.as_str()]
            );
            assert!(runtime
                .provider_quarantine
                .is_quarantined(&ProviderId::Google, runtime.provider_now()));

            *runtime.state.write().unwrap() = state_from_provider_config(provider_config(
                ProviderId::DeepSeek,
                "deepseek-v4-pro",
                true,
            ))
            .unwrap();
            runtime
                .test_dispatch_status
                .insert(ProviderId::DeepSeek.as_str(), 503);
            let later = runtime
                .prompt(
                    provider_refusal_prompt(&runtime),
                    PromptControl::yolo(false).without_tools(),
                )
                .await;
            assert!(
                later.ok,
                "unrefused fake fallback must serve: {}",
                later.stderr
            );
            assert_eq!(
                *runtime.test_dispatch_attempts.lock().unwrap(),
                [
                    ProviderId::Google.as_str(),
                    ProviderId::DeepSeek.as_str(),
                    ProviderId::Fake.as_str()
                ]
            );
            assert_eq!(runtime.fallback_providers(), ["fake/fake-ok"]);
            let detail = runtime.session_detail(later.session_id.unwrap()).unwrap();
            assert_eq!(
                detail
                    .transcript
                    .iter()
                    .filter(|entry| entry.role == "user")
                    .count(),
                1
            );
            std::fs::remove_dir_all(&runtime.config_dir).unwrap();
        }
    }

    #[tokio::test]
    async fn provider_refusal_alternate_dispatch_is_excluded_from_the_next_turn() {
        for status in [401, 403] {
            let mut runtime = provider_refusal_runtime(
                "refusal-alternate",
                provider_env(&[
                    ("OCEAN_PROVIDER_FALLBACK", "claude-fable-5-1, fake-ok"),
                    ("CLAUDE_CODE_ACCESS_TOKEN", "synthetic-bearer"),
                ]),
            );
            runtime
                .test_dispatch_status
                .insert(ProviderId::Google.as_str(), 503);
            runtime
                .test_dispatch_status
                .insert(ProviderId::ClaudeCode.as_str(), status);
            let refused = runtime
                .prompt(
                    provider_refusal_prompt(&runtime),
                    PromptControl::yolo(false).without_tools(),
                )
                .await;
            assert!(!refused.ok, "one refused alternate is final");
            assert!(refused.stderr.contains(&format!("status {status}")));
            assert_eq!(
                *runtime.test_dispatch_attempts.lock().unwrap(),
                [ProviderId::Google.as_str(), ProviderId::ClaudeCode.as_str()]
            );
            assert!(!runtime
                .provider_quarantine
                .is_quarantined(&ProviderId::Google, runtime.provider_now()));
            assert_eq!(runtime.fallback_providers(), ["fake/fake-ok"]);

            let served = runtime
                .prompt(
                    provider_refusal_prompt(&runtime),
                    PromptControl::yolo(false).without_tools(),
                )
                .await;
            assert!(
                served.ok,
                "next turn must skip the refused alternate: {}",
                served.stderr
            );
            assert_eq!(
                *runtime.test_dispatch_attempts.lock().unwrap(),
                [
                    ProviderId::Google.as_str(),
                    ProviderId::ClaudeCode.as_str(),
                    ProviderId::Google.as_str(),
                    ProviderId::Fake.as_str()
                ]
            );
            let detail = runtime.session_detail(served.session_id.unwrap()).unwrap();
            assert_eq!(
                detail
                    .transcript
                    .iter()
                    .filter(|entry| entry.role == "user")
                    .count(),
                1
            );
            std::fs::remove_dir_all(&runtime.config_dir).unwrap();
        }
    }

    #[tokio::test]
    async fn provider_refusal_success_clears_primary_and_expired_alternate_evidence() {
        let primary = provider_refusal_runtime("refusal-primary-recovery", provider_env(&[]));
        *primary.state.write().unwrap() =
            state_from_provider_config(provider_config(ProviderId::Fake, "fake-ok", false))
                .unwrap();
        let rejected_at = primary.provider_now();
        primary
            .provider_quarantine
            .note_auth_rejected(&ProviderId::Fake, rejected_at);
        assert!(
            primary
                .prompt(
                    provider_refusal_prompt(&primary),
                    PromptControl::yolo(false).without_tools()
                )
                .await
                .ok
        );
        assert!(
            !primary
                .provider_quarantine
                .is_quarantined(&ProviderId::Fake, rejected_at),
            "successful explicit primary removes evidence, rather than aging it"
        );

        let mut alternate = provider_refusal_runtime(
            "refusal-alternate-recovery",
            provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]),
        );
        alternate
            .test_dispatch_status
            .insert(ProviderId::Google.as_str(), 503);
        let rejected_at = alternate.provider_now();
        alternate
            .provider_quarantine
            .note_auth_rejected(&ProviderId::Fake, rejected_at);
        let blocked = alternate
            .prompt(
                provider_refusal_prompt(&alternate),
                PromptControl::yolo(false).without_tools(),
            )
            .await;
        assert!(!blocked.ok);
        assert_eq!(
            *alternate.test_dispatch_attempts.lock().unwrap(),
            [ProviderId::Google.as_str()]
        );
        alternate.test_provider_now = Some(rejected_at + PROVIDER_REFUSAL_TTL);
        assert_eq!(alternate.fallback_providers(), ["fake/fake-ok"]);
        let recovered = alternate
            .prompt(
                provider_refusal_prompt(&alternate),
                PromptControl::yolo(false).without_tools(),
            )
            .await;
        assert!(
            recovered.ok,
            "expired fallback must recover: {}",
            recovered.stderr
        );
        assert_eq!(
            *alternate.test_dispatch_attempts.lock().unwrap(),
            [
                ProviderId::Google.as_str(),
                ProviderId::Google.as_str(),
                ProviderId::Fake.as_str()
            ]
        );
        assert!(
            !alternate
                .provider_quarantine
                .is_quarantined(&ProviderId::Fake, rejected_at),
            "success clears the record even when inspected at its original instant"
        );
        std::fs::remove_dir_all(&primary.config_dir).unwrap();
        std::fs::remove_dir_all(&alternate.config_dir).unwrap();
    }

    // `failover_eligible`: a pre-stream availability failure (nothing streamed +
    // transient cause) IS eligible.
    #[test]
    fn failover_eligible_for_prestream_availability_error() {
        let err: anyhow::Error = TurnFailure {
            stdout: String::new(),
            stderr: String::new(),
            streamed_output: false,
            usage: TokenUsage::default(),
            model_rounds: 0,
            error: anyhow::Error::new(AgentError::Provider(ocean_protocol::Error::ProviderError {
                status: 503,
                body: "overloaded".into(),
            })),
        }
        .into();
        assert!(failover_eligible(&err));
    }

    // `failover_eligible`: once output streamed, the SAME availability error is
    // NOT eligible — this is the mid-stream safety gate that prevents replaying
    // tool side effects against a second provider.
    #[test]
    fn no_failover_after_output_streamed_even_on_availability_error() {
        let err: anyhow::Error = TurnFailure {
            stdout: String::new(),
            stderr: String::new(),
            streamed_output: true,
            usage: TokenUsage::default(),
            model_rounds: 0,
            error: anyhow::Error::new(AgentError::Provider(ocean_protocol::Error::ProviderError {
                status: 503,
                body: "overloaded".into(),
            })),
        }
        .into();
        assert!(
            !failover_eligible(&err),
            "a turn that already streamed must never fail over"
        );
    }

    // A reroute caused by a busy or silent local model reads "local model busy";
    // any other 503 keeps "server error".
    #[test]
    fn reroute_reason_names_a_busy_local_model() {
        let failure = |status: u16, body: &str| -> anyhow::Error {
            TurnFailure {
                stdout: String::new(),
                stderr: String::new(),
                streamed_output: false,
                usage: TokenUsage::default(),
                model_rounds: 0,
                error: anyhow::Error::new(AgentError::Provider(
                    ocean_protocol::Error::ProviderError {
                        status,
                        body: body.into(),
                    },
                )),
            }
            .into()
        };
        assert_eq!(
            reroute_reason_for(&failure(503, "local model unavailable: qwen is busy")),
            "local model busy"
        );
        assert_eq!(
            reroute_reason_for(&failure(503, "upstream overloaded")),
            "server error"
        );
    }

    // A spent account or a model outside the plan moves the turn to another
    // provider, and the announced reason is a fixed word, never the body.
    #[test]
    fn a_spent_account_fails_over_with_a_fixed_reason() {
        for (status, body, reason) in [
            (429, "slow down", "rate limited"),
            (
                429,
                r#"{"error":{"type":"usage_limit_reached"}}"#,
                "usage limit reached",
            ),
            (402, "upstream text", "no balance"),
            (
                429,
                r#"{"error":{"type":"usage_not_included"}}"#,
                "model unavailable",
            ),
        ] {
            let err: anyhow::Error = TurnFailure {
                stdout: String::new(),
                stderr: String::new(),
                streamed_output: false,
                usage: TokenUsage::default(),
                model_rounds: 0,
                error: anyhow::Error::new(AgentError::Provider(
                    ocean_protocol::Error::ProviderError {
                        status,
                        body: body.into(),
                    },
                )),
            }
            .into();
            assert!(failover_eligible(&err), "{status} {body}");
            assert_eq!(reroute_reason_for(&err), reason, "{status} {body}");
        }
    }

    // `failover_eligible`: a user/content error (4xx other than 429) is NOT
    // eligible even pre-stream — it would fail identically on any provider.
    #[test]
    fn no_failover_on_user_error() {
        let err: anyhow::Error = TurnFailure {
            stdout: String::new(),
            stderr: String::new(),
            streamed_output: false,
            usage: TokenUsage::default(),
            model_rounds: 0,
            error: anyhow::Error::new(AgentError::Provider(ocean_protocol::Error::ProviderError {
                status: 400,
                body: "bad request".into(),
            })),
        }
        .into();
        assert!(!failover_eligible(&err));
    }

    // `failover_eligible`: a plain error that isn't a `TurnFailure` (e.g. a
    // pre-stream session/config error) is conservatively NOT eligible.
    #[test]
    fn no_failover_for_non_turnfailure_errors() {
        let err = anyhow::anyhow!("session not found");
        assert!(!failover_eligible(&err));
    }

    // `unwrap_turn_failure` strips the wrapper so the existing AgentError
    // downcast (e.g. the 408 timeout mapping) keeps working.
    #[test]
    fn unwrap_turn_failure_recovers_the_inner_agent_error() {
        let wrapped: anyhow::Error = TurnFailure {
            stdout: String::new(),
            stderr: String::new(),
            streamed_output: false,
            usage: TokenUsage::default(),
            model_rounds: 0,
            error: anyhow::Error::new(AgentError::Timeout { secs: 300 }),
        }
        .into();
        let inner = unwrap_turn_failure(wrapped);
        assert!(
            matches!(
                inner.downcast_ref::<AgentError>(),
                Some(AgentError::Timeout { secs: 300 })
            ),
            "the inner AgentError::Timeout must survive unwrapping"
        );
        // A non-TurnFailure passes through untouched.
        let plain = anyhow::anyhow!("plain");
        assert_eq!(unwrap_turn_failure(plain).to_string(), "plain");
    }

    // The Fake dispatch must also key off the EFFECTIVE state. A Fake global
    // model with no credential still runs the fake path (no remote call), which
    // confirms the dispatch reads the resolved snapshot `prompt()` hands down.
    #[tokio::test]
    async fn fake_global_without_override_still_takes_fake_path() {
        let config_dir = temp_config_dir("fake-effective-dispatch");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: "hi".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(false),
            )
            .await;
        assert!(res.ok, "fake provider should run without credentials");
        assert!(res.stdout.contains("OCEAN_FAKE_OK"));
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[tokio::test]
    async fn fallback_dispatch_reuses_durable_accepted_user_without_duplication() {
        let config_dir = temp_config_dir("fallback-accepted-user");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        let snapshot = runtime.state.read().unwrap().clone();
        let session_id = SessionId::new_v4();
        let mut stored = session::Session::new_with_id(session_id, &snapshot.model);
        stored.bind_workspace(Path::new("."));
        stored.replace_messages(vec![Message::user_text("hello")]);
        session::save(&config_dir, &stored).expect("save accepted user checkpoint");

        runtime
            .run_fake_prompt(
                PromptRequest {
                    prompt: "hello".into(),
                    images: None,
                    request_id: None,
                    session_id: Some(session_id),
                    create_if_missing: false,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(false),
                &snapshot,
                true,
            )
            .await
            .expect("fallback dispatch succeeds");

        let detail = runtime.session_detail(session_id).expect("session detail");
        assert_eq!(detail.messages.len(), 2);
        assert_eq!(
            detail
                .transcript
                .iter()
                .filter(|entry| entry.role == "user")
                .count(),
            1,
            "fallback must not append the accepted prompt twice"
        );
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[tokio::test]
    async fn fake_provider_bypasses_remote_streaming_without_api_key() {
        let config_dir = temp_config_dir("fake-provider");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );

        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: "Reply exactly: OCEAN_OK".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(false),
            )
            .await;

        assert!(res.ok);
        assert_eq!(res.stdout, "OCEAN_FAKE_OK\n");
        assert!(res.stderr.is_empty());
        assert_eq!(runtime.list_sessions(None).unwrap().len(), 1);

        let detail = runtime.session_detail(res.session_id.unwrap()).unwrap();
        assert_eq!(detail.state, SessionRunState::Stored);
        assert!(detail.resumable);
        assert_eq!(detail.turns, 2);
        assert_eq!(detail.transcript[0].role, "user");
        assert!(detail.transcript[0].text.contains("OCEAN_OK"));
        assert_eq!(detail.transcript[1].role, "assistant");
        assert_eq!(detail.transcript[1].text, "OCEAN_FAKE_OK");
        assert_eq!(detail.messages.len(), 2);
        let _ = std::fs::remove_dir_all(config_dir);
    }

    /// OCEAN-127: the fake provider must stream its assistant reply through the
    /// `event_sink` as an `AgentEvent::TextDelta`, the same channel the real
    /// provider uses. The daemon bridge turns this into
    /// `AssistantTextDelta` on the scoped `?session_id=` SSE stream, which is
    /// the only source the TUI/web transcript renders from. Before the fix the
    /// fake path emitted nothing, so a scoped subscriber saw only
    /// `turn_started` + `turn_finished` and the reply never rendered.
    #[tokio::test]
    async fn fake_provider_streams_assistant_text_delta_on_event_sink() {
        let config_dir = temp_config_dir("fake-delta");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );

        let (tx, mut rx) = mpsc::unbounded_channel::<AgentEvent>();
        let control = PromptControl::yolo(false).with_event_sink(tx);

        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: "Reply exactly: OCEAN_OK".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                control,
            )
            .await;

        assert!(res.ok);
        let session_id = res.session_id.unwrap();

        // Drain the sink and find the streamed assistant text delta.
        let mut deltas: Vec<(Option<String>, String)> = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::TextDelta { session_id, delta } = ev {
                deltas.push((session_id, delta));
            }
        }

        assert_eq!(
            deltas.len(),
            1,
            "fake provider should emit exactly one assistant text delta"
        );
        assert_eq!(deltas[0].1, "OCEAN_FAKE_OK");
        // The delta must carry the turn's session id so the daemon bridge can
        // scope the AssistantTextDelta to the `?session_id=` subscriber.
        assert_eq!(
            deltas[0].0.as_deref(),
            Some(session_id.to_string().as_str())
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[tokio::test]
    async fn unknown_session_id_errors_instead_of_silently_creating() {
        // Strict resume: a supplied-but-unknown session id with create_if_missing
        // = false must fail, and must NOT leave a fresh transcript behind under
        // that id. This is the daemon-side fix for stale-client-id bugs.
        let config_dir = temp_config_dir("strict-resume");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        let ghost = SessionId::new_v4();
        let res = runtime
            .prompt(
                PromptRequest {
                    prompt: "resume a session that doesn't exist".into(),
                    images: None,
                    request_id: None,
                    session_id: Some(ghost),
                    create_if_missing: false,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(false),
            )
            .await;
        assert!(!res.ok, "strict resume of unknown session must fail");
        assert!(
            res.stderr.contains("session not found"),
            "stderr: {}",
            res.stderr
        );
        // And no session was created under the ghost id.
        assert!(runtime.session_detail(ghost).is_err());
        assert!(runtime.list_sessions(None).unwrap().is_empty());

        // But with create_if_missing: true, the same id is accepted.
        let ok = runtime
            .prompt(
                PromptRequest {
                    prompt: "now create it".into(),
                    images: None,
                    request_id: None,
                    session_id: Some(ghost),
                    create_if_missing: true,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(false),
            )
            .await;
        assert!(
            ok.ok,
            "create_if_missing should accept a new id: {}",
            ok.stderr
        );
        assert_eq!(ok.session_id, Some(ghost));
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[tokio::test]
    async fn concurrent_turns_on_same_session_serialize_without_lost_updates() {
        // Two turns fired at the same session concurrently must not clobber
        // each other: both user prompts (and both assistant replies) must
        // survive in the final transcript. Without the per-session lock, the
        // last save wins and one turn's messages vanish.
        let config_dir = temp_config_dir("concurrent-turns");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );

        // First turn creates the session; capture its id.
        let first = runtime
            .prompt(
                PromptRequest {
                    prompt: "first".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(false),
            )
            .await;
        assert!(first.ok);
        let sid = first.session_id.unwrap();

        // Now fire two more turns at that same session at once.
        let mk = |p: &str| PromptRequest {
            prompt: p.into(),
            images: None,
            request_id: None,
            session_id: Some(sid),
            create_if_missing: false,
            max_turns: None,
            yolo: false,
            cwd: ".".into(),
            project_id: None,
            client_type: None,
            decision_token: None,
        };
        let (a, b) = tokio::join!(
            runtime.prompt(mk("alpha"), PromptControl::yolo(false)),
            runtime.prompt(mk("bravo"), PromptControl::yolo(false)),
        );
        assert!(a.ok && b.ok);

        // Final transcript must contain all three user prompts.
        let detail = runtime.session_detail(sid).unwrap();
        let user_texts: Vec<String> = detail
            .transcript
            .iter()
            .filter(|t| t.role == "user")
            .map(|t| t.text.clone())
            .collect();
        assert!(
            user_texts.iter().any(|t| t.contains("first")),
            "lost 'first': {user_texts:?}"
        );
        assert!(
            user_texts.iter().any(|t| t.contains("alpha")),
            "lost 'alpha': {user_texts:?}"
        );
        assert!(
            user_texts.iter().any(|t| t.contains("bravo")),
            "lost 'bravo': {user_texts:?}"
        );
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[tokio::test]
    async fn many_concurrent_turns_serialize_with_exact_transcript_integrity() {
        // Harder version of the two-turn test: fire N turns at the SAME session
        // all at once and prove the per-session lock serializes load→save with
        // (a) no lost update — every distinct prompt survives, (b) no
        // duplication — each survives exactly once, (c) no corruption — the
        // final transcript is a clean user→assistant alternation of the exact
        // expected length. Without serialization, concurrent load/append/save
        // races drop messages and/or desync the user/assistant pairing.
        const N: usize = 12;
        let config_dir = temp_config_dir("many-concurrent-turns");
        let runtime = Arc::new(runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        ));

        // Seed the session so all N concurrent turns target a known id.
        let seed = runtime
            .prompt(
                PromptRequest {
                    prompt: "seed".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: None,
                    yolo: false,
                    cwd: ".".into(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                PromptControl::yolo(false),
            )
            .await;
        assert!(seed.ok);
        let sid = seed.session_id.unwrap();

        // Each task carries a uniquely-numbered prompt so we can verify the
        // exact set survives (no lost update, no duplicate).
        let mut handles = Vec::with_capacity(N);
        for i in 0..N {
            let rt = Arc::clone(&runtime);
            handles.push(tokio::spawn(async move {
                rt.prompt(
                    PromptRequest {
                        prompt: format!("concurrent-prompt-{i}"),
                        images: None,
                        request_id: None,
                        session_id: Some(sid),
                        create_if_missing: false,
                        max_turns: None,
                        yolo: false,
                        cwd: ".".into(),
                        project_id: None,
                        client_type: None,
                        decision_token: None,
                    },
                    PromptControl::yolo(false),
                )
                .await
            }));
        }
        for h in handles {
            let res = h.await.unwrap();
            assert!(res.ok, "a concurrent turn failed: {}", res.stderr);
        }

        let detail = runtime.session_detail(sid).unwrap();

        // (a) + (b): every numbered prompt is present exactly once. The fake
        // provider prefixes a surface flag, so match on the unique suffix.
        let user_texts: Vec<&str> = detail
            .transcript
            .iter()
            .filter(|t| t.role == "user")
            .map(|t| t.text.as_str())
            .collect();
        // Match on the exact trailing token (the stored text is
        // `[FLAG] concurrent-prompt-N`), so `…-1` doesn't substring-collide with
        // `…-10`/`…-11`.
        for i in 0..N {
            let needle = format!("concurrent-prompt-{i}");
            let hits = user_texts.iter().filter(|t| t.ends_with(&needle)).count();
            assert_eq!(
                hits, 1,
                "prompt {i} should appear exactly once, found {hits} in {user_texts:?}"
            );
        }
        // Plus the seed: N concurrent + 1 seed distinct user turns.
        assert!(user_texts.iter().any(|t| t.contains("seed")));

        // (c) no corruption: transcript is a strict user→assistant alternation
        // of exactly 2*(N+1) entries — every saved user turn kept its paired
        // assistant reply, none interleaved or clobbered.
        assert_eq!(
            detail.transcript.len(),
            2 * (N + 1),
            "expected {} entries, got {}",
            2 * (N + 1),
            detail.transcript.len()
        );
        for (idx, entry) in detail.transcript.iter().enumerate() {
            let expected = if idx % 2 == 0 { "user" } else { "assistant" };
            assert_eq!(
                entry.role, expected,
                "entry {idx} should be {expected}, transcript desynced"
            );
        }
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn session_detail_reports_corrupt_session_file() {
        let config_dir = temp_config_dir("corrupt-session");
        let id = SessionId::new_v4();
        let dir = session::sessions_dir(&config_dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.json")), "{not-json").unwrap();

        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        let error = runtime.session_detail(id).unwrap_err();
        assert!(error
            .chain()
            .all(|cause| cause.downcast_ref::<std::io::Error>().is_none()));
        let chain = error
            .chain()
            .map(|cause| cause.to_string())
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(
            chain.contains("expected") || chain.contains("key"),
            "corrupt session error should surface a parse failure, got: {chain}"
        );
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn session_detail_includes_tool_context_when_persisted() {
        let config_dir = temp_config_dir("tool-context");
        let model =
            model_from_provider_config(&provider_config(ProviderId::Fake, "fake-ok", false))
                .unwrap();
        let mut session = session::Session::new(&model);
        let tool_call_id = "call-1".to_string();
        session.replace_messages(vec![
            Message::user_text("inspect workspace"),
            Message::Assistant(AssistantMessage {
                content: vec![
                    Content::text("visible answer"),
                    Content::Thinking {
                        thinking: "private reasoning sentinel".into(),
                        thinking_signature: None,
                    },
                    Content::ToolCall {
                        id: tool_call_id.clone(),
                        name: "read".into(),
                        arguments: serde_json::json!({"path": "README.md"}),
                        thought_signature: None,
                    },
                ],
                api: model.api.clone(),
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: ocean_protocol::now_ms(),
            }),
            Message::ToolResult(ocean_protocol::ToolResultMessage {
                tool_call_id,
                tool_name: "read".into(),
                content: vec![Content::text("contents")],
                is_error: false,
                timestamp: ocean_protocol::now_ms(),
            }),
        ]);
        session::save(&config_dir, &session).unwrap();

        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        let detail = runtime.session_detail(session.id).unwrap();
        assert_eq!(detail.transcript[1].text, "visible answer");
        assert!(!detail.transcript[1].text.contains("private reasoning"));
        assert_eq!(detail.tool_context.len(), 2);
        assert_eq!(detail.tool_context[0].kind, "call");
        assert_eq!(detail.tool_context[0].tool_name, "read");
        assert_eq!(detail.tool_context[1].kind, "result");
        assert_eq!(detail.tool_context[1].text, "contents");
        let sync = session::session_sync_snapshot(&session);
        assert_eq!(sync.transcript.len(), 2);
        assert!(sync.transcript.iter().all(|entry| entry.role != "tool"));
        assert!(sync.transcript.iter().all(|entry| entry.images.is_empty()));
        assert!(sync
            .transcript
            .iter()
            .all(|entry| !entry.text.contains("private reasoning") && entry.text != "contents"));
        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn session_sync_snapshot_bounds_rows_and_text_without_full_detail_projection() {
        let model =
            model_from_provider_config(&provider_config(ProviderId::Fake, "fake-ok", false))
                .unwrap();
        let mut session = session::Session::new(&model);
        let mut messages = vec![Message::ToolResult(ocean_protocol::ToolResultMessage {
            tool_call_id: "secret-call".into(),
            tool_name: "read".into(),
            content: vec![Content::text("secret tool output")],
            is_error: false,
            timestamp: ocean_protocol::now_ms(),
        })];
        messages.extend((0..514).map(|index| Message::user_text(format!("visible-{index}"))));
        session.replace_messages(messages);
        let sync = session::session_sync_snapshot(&session);
        assert_eq!(
            sync.transcript.len(),
            ocean_core::SESSION_SYNC_MAX_VISIBLE_MESSAGES
        );
        assert_eq!(sync.truncated_messages, 2);
        assert!(sync.transcript.iter().all(|entry| entry.role == "user"));

        let mut tool_only = vec![Message::user_text("visible row survives")];
        tool_only.extend((0..513).map(|index| {
            Message::Assistant(AssistantMessage {
                content: vec![Content::ToolCall {
                    id: format!("call-{index}"),
                    name: "read".into(),
                    arguments: serde_json::json!({"path": "README.md"}),
                    thought_signature: None,
                }],
                api: model.api.clone(),
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: ocean_protocol::now_ms(),
            })
        }));
        session.replace_messages(tool_only);
        let sync = session::session_sync_snapshot(&session);
        assert_eq!(sync.transcript.len(), 1);
        assert_eq!(sync.transcript[0].text, "visible row survives");
        assert_eq!(sync.truncated_messages, 0);

        session.replace_messages(vec![Message::user_text(
            "é".repeat((ocean_core::SESSION_SYNC_MAX_VISIBLE_TEXT_BYTES / 2) + 16),
        )]);
        let sync = session::session_sync_snapshot(&session);
        assert_eq!(sync.transcript.len(), 1);
        assert!(sync.transcript[0].text.len() <= ocean_core::SESSION_SYNC_MAX_VISIBLE_TEXT_BYTES);
        assert!(sync.truncated_text_bytes > 0);
    }

    // ---- OCEAN-250: collection-list pagination -----------------------------

    #[test]
    fn clamp_list_limit_defaults_and_clamps() {
        assert_eq!(clamp_list_limit(None), DEFAULT_LIST_LIMIT);
        assert_eq!(clamp_list_limit(Some(usize::MAX)), MAX_LIST_LIMIT);
        // 0 floors to 1 so it can never request an empty-yet-has_more page.
        assert_eq!(clamp_list_limit(Some(0)), 1);
        assert_eq!(clamp_list_limit(Some(50)), 50);
    }

    #[test]
    fn paginate_by_id_caps_and_returns_cursor() {
        let items: Vec<u32> = (0..10).collect();
        let page = paginate_by_id(items, None, Some(4), |n| n.to_string());
        assert_eq!(page.items, vec![0, 1, 2, 3]);
        assert!(page.has_more);
        assert_eq!(page.next_cursor.as_deref(), Some("3"));
    }

    #[test]
    fn paginate_by_id_resumes_after_cursor_and_walks_to_end() {
        // Page the whole list in steps of 3 via the cursor; reconstruct it all.
        let total = 17usize;
        let all: Vec<usize> = (0..total).collect();
        let mut collected: Vec<usize> = Vec::new();
        let mut after: Option<String> = None;
        let mut guard = 0;
        loop {
            guard += 1;
            assert!(guard <= total + 2, "paging must terminate");
            let page = paginate_by_id(all.clone(), after.as_deref(), Some(3), |n| n.to_string());
            collected.extend(page.items.iter().copied());
            match page.next_cursor {
                Some(c) => {
                    assert!(page.has_more);
                    after = Some(c);
                }
                None => {
                    assert!(!page.has_more, "no cursor ⇒ no more pages");
                    break;
                }
            }
        }
        assert_eq!(collected, all, "every item once, in order");
    }

    #[test]
    fn paginate_by_id_full_final_page_has_no_cursor() {
        let items: Vec<u32> = (0..5).collect();
        let page = paginate_by_id(items, None, Some(5), |n| n.to_string());
        assert_eq!(page.items.len(), 5);
        assert!(!page.has_more, "a full final page is not has_more");
        assert_eq!(page.next_cursor, None);
    }

    #[test]
    fn paginate_by_id_unknown_cursor_falls_back_to_start() {
        // A cursor matching nothing (item removed since) resumes from the top
        // rather than erroring — resilient to a stale cursor.
        let items: Vec<u32> = (0..4).collect();
        let page = paginate_by_id(items, Some("nope"), Some(2), |n| n.to_string());
        assert_eq!(page.items, vec![0, 1]);
        assert!(page.has_more);
        assert_eq!(page.next_cursor.as_deref(), Some("1"));
    }

    #[test]
    fn paginate_by_id_default_cap_bounds_a_large_list() {
        // More items than the default cap ⇒ exactly the cap, with more pages.
        let big: Vec<usize> = (0..(DEFAULT_LIST_LIMIT + 25)).collect();
        let page = paginate_by_id(big, None, None, |n| n.to_string());
        assert_eq!(page.items.len(), DEFAULT_LIST_LIMIT);
        assert!(page.has_more, "rows beyond the cap mean more pages");
    }

    #[test]
    fn sort_projects_newest_first_orders_by_updated_then_id() {
        use ocean_core::ProjectConfig;
        let mk = |updated: i64| Project {
            id: uuid::Uuid::new_v4(),
            name: "p".into(),
            workspace_root: "/x".into(),
            config: ProjectConfig::default(),
            created_ms: 0,
            updated_ms: updated,
        };
        let mut projects = vec![mk(100), mk(300), mk(200)];
        sort_projects_newest_first(&mut projects);
        assert_eq!(projects[0].updated_ms, 300);
        assert_eq!(projects[1].updated_ms, 200);
        assert_eq!(projects[2].updated_ms, 100);
    }

    #[test]
    fn owning_project_for_root_resolves_registered_main_repo_for_linked_worktree() {
        if std::process::Command::new("git")
            .arg("--version")
            .status()
            .map(|status| !status.success())
            .unwrap_or(true)
        {
            return;
        }

        let assert_command = |command: &mut std::process::Command, label: &str| {
            let status = command.status().expect(label);
            assert!(status.success(), "{label} failed with status {status}");
        };

        let config_dir = temp_config_dir("worktree-project-owner");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );
        let repos = tempfile::tempdir().expect("tempdir");
        let main_root = repos.path().join("main");
        assert_command(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(&main_root),
            "git init",
        );

        std::fs::write(main_root.join("README.md"), "ocean\n").expect("write seed file");
        assert_command(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&main_root)
                .args(["add", "README.md"]),
            "git add",
        );
        assert_command(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&main_root)
                .args([
                    "-c",
                    "user.name=Ocean Test",
                    "-c",
                    "user.email=ocean-test@example.invalid",
                    "commit",
                    "-q",
                    "-m",
                    "initial",
                ]),
            "git commit",
        );

        let worktree_root = repos.path().join("linked");
        assert_command(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&main_root)
                .args(["worktree", "add", "-q", "-b", "linked-worktree-test"])
                .arg(&worktree_root),
            "git worktree add",
        );

        let main_root = main_root.canonicalize().expect("canonical main root");
        let main_root_str = main_root.to_string_lossy().into_owned();
        let project_id = uuid::Uuid::new_v4();
        let stored = runtime
            .upsert_project(
                Project {
                    id: project_id,
                    name: "main repo".into(),
                    workspace_root: main_root_str,
                    config: ocean_core::ProjectConfig::default(),
                    created_ms: 10,
                    updated_ms: 10,
                },
                20,
            )
            .unwrap();

        let worktree_root = worktree_root
            .canonicalize()
            .expect("canonical worktree root");
        let worktree_root_str = worktree_root.to_string_lossy();
        let owner = runtime
            .owning_project_for_root(&worktree_root_str)
            .expect("linked worktree should resolve to the registered main repo project");
        assert_eq!(owner.id, stored.id);
        assert_eq!(owner.workspace_root, stored.workspace_root);

        let unrelated = tempfile::tempdir().expect("unrelated tempdir");
        let unrelated = unrelated
            .path()
            .canonicalize()
            .expect("canonical unrelated dir");
        let unrelated_str = unrelated.to_string_lossy();
        assert!(
            runtime.owning_project_for_root(&unrelated_str).is_none(),
            "an unrelated directory must not claim the registered repo project"
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn owning_project_index_maps_each_distinct_root_to_its_project() {
        // Two projects at distinct roots → the index holds both, each root keyed
        // to its own project by id. No git is involved: owning_project_index
        // reads projects.json once (the perf fix for the sessions endpoint).
        let config_dir = temp_config_dir("owning-project-index-distinct");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );

        let mk = |id: uuid::Uuid, name: &str, root: &str, ts: i64| Project {
            id,
            name: name.into(),
            workspace_root: root.into(),
            config: ocean_core::ProjectConfig::default(),
            created_ms: ts,
            updated_ms: ts,
        };

        let alpha_id = uuid::Uuid::new_v4();
        let beta_id = uuid::Uuid::new_v4();
        // upsert appends distinct-id projects in insertion order.
        runtime
            .upsert_project(mk(alpha_id, "alpha", "/srv/alpha", 100), 100)
            .unwrap();
        runtime
            .upsert_project(mk(beta_id, "beta", "/srv/beta", 200), 200)
            .unwrap();

        let index = runtime.owning_project_index().unwrap();
        assert_eq!(index.len(), 2, "both distinct-root projects are present");
        assert_eq!(
            index.get("/srv/alpha").map(|p| p.id),
            Some(alpha_id),
            "alpha's root maps to alpha"
        );
        assert_eq!(
            index.get("/srv/beta").map(|p| p.id),
            Some(beta_id),
            "beta's root maps to beta"
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn owning_project_index_keeps_first_stored_project_for_a_duplicate_root() {
        // Two projects claim the SAME workspace_root. owning_project_index walks
        // projects in stored order and is first-match-wins (entry().or_insert),
        // exactly mirroring project_for_workspace / find_by_workspace
        // (load_all().into_iter().find). The batch path and the per-session
        // detail path MUST resolve a duplicate root to the same owner, so we
        // assert agreement between the two here.
        let config_dir = temp_config_dir("owning-project-index-duplicate-root");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );

        let mk = |id: uuid::Uuid, name: &str, root: &str, ts: i64| Project {
            id,
            name: name.into(),
            workspace_root: root.into(),
            config: ocean_core::ProjectConfig::default(),
            created_ms: ts,
            updated_ms: ts,
        };

        let shared_root = "/srv/shared";
        let first_id = uuid::Uuid::new_v4();
        let second_id = uuid::Uuid::new_v4();
        // upsert appends distinct-id projects in stored order, so `first` leads.
        runtime
            .upsert_project(mk(first_id, "first", shared_root, 100), 100)
            .unwrap();
        runtime
            .upsert_project(mk(second_id, "second", shared_root, 200), 200)
            .unwrap();

        let index = runtime.owning_project_index().unwrap();
        assert_eq!(
            index.len(),
            1,
            "a duplicate root collapses to a single entry"
        );
        let indexed = index
            .get(shared_root)
            .expect("the shared root is present once");
        assert_eq!(
            indexed.id, first_id,
            "the first-stored project wins for a duplicate root"
        );

        // Consistency: the single-root lookup the detail path uses agrees.
        let lookup = runtime
            .project_for_workspace(shared_root)
            .unwrap()
            .expect("project_for_workspace resolves the shared root");
        assert_eq!(
            lookup.id, first_id,
            "project_for_workspace and owning_project_index agree on duplicate roots"
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn owning_project_index_skips_empty_root_and_misses_unregistered_roots() {
        // A project whose workspace_root is the empty string is skipped (never
        // keyed), and a root no project claims is simply absent from the map.
        let config_dir = temp_config_dir("owning-project-index-empty-and-miss");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );

        let claimed_id = uuid::Uuid::new_v4();
        runtime
            .upsert_project(
                Project {
                    id: claimed_id,
                    name: "claimed".into(),
                    workspace_root: "/srv/claimed".into(),
                    config: ocean_core::ProjectConfig::default(),
                    created_ms: 100,
                    updated_ms: 100,
                },
                100,
            )
            .unwrap();
        runtime
            .upsert_project(
                Project {
                    id: uuid::Uuid::new_v4(),
                    name: "rootless".into(),
                    workspace_root: String::new(),
                    config: ocean_core::ProjectConfig::default(),
                    created_ms: 200,
                    updated_ms: 200,
                },
                200,
            )
            .unwrap();

        let index = runtime.owning_project_index().unwrap();
        assert_eq!(
            index.len(),
            1,
            "only the project with a non-empty root is indexed"
        );
        assert!(
            !index.contains_key(""),
            "an empty workspace_root is never a key"
        );
        assert_eq!(
            index.get("/srv/claimed").map(|p| p.id),
            Some(claimed_id),
            "the claimed root maps to its project"
        );
        assert!(
            !index.contains_key("/srv/nobody-claims-this"),
            "an unregistered root is absent"
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn list_projects_page_is_bounded_and_pageable() {
        let config_dir = temp_config_dir("list-projects-page");
        let runtime = runtime(
            config_dir.clone(),
            provider_config(ProviderId::Fake, "fake-ok", false),
        );

        // 5 projects, each newer than the last so the order is deterministic.
        for i in 0..5i64 {
            let p = Project {
                id: uuid::Uuid::new_v4(),
                name: format!("proj-{i}"),
                workspace_root: format!("/dev/p{i}"),
                config: ocean_core::ProjectConfig::default(),
                created_ms: 1000 + i,
                updated_ms: 1000 + i,
            };
            runtime.upsert_project(p, 1000 + i).unwrap();
        }

        // First page of 2 (newest-first: proj-4, proj-3).
        let page1 = runtime.list_projects_page(None, Some(2)).unwrap();
        assert_eq!(page1.items.len(), 2);
        assert_eq!(page1.items[0].name, "proj-4");
        assert_eq!(page1.items[1].name, "proj-3");
        assert!(page1.has_more);
        let cursor = page1.next_cursor.clone().expect("more pages ⇒ cursor");
        assert_eq!(cursor, page1.items[1].id.to_string());

        // Walk to the end with the cursor; collect everything once.
        let mut names: Vec<String> = page1.items.iter().map(|p| p.name.clone()).collect();
        let mut after = Some(cursor);
        loop {
            let page = runtime
                .list_projects_page(after.as_deref(), Some(2))
                .unwrap();
            names.extend(page.items.iter().map(|p| p.name.clone()));
            match page.next_cursor {
                Some(c) => after = Some(c),
                None => break,
            }
        }
        assert_eq!(
            names,
            vec!["proj-4", "proj-3", "proj-2", "proj-1", "proj-0"],
            "paging reconstructs the full newest-first order exactly once"
        );

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn list_sessions_carries_client_type_cwd_and_user_count() {
        let config_dir = temp_config_dir("list-sessions-summary-fields");
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
        let marker = ocean_core::CONTINUATION_MARKER;

        let mut s = session::Session::new(&model);
        s.workspace_root = Some("/tmp/project-a".into());
        s.cwd = Some("/tmp/project-a/app".into());
        s.client_type = Some("tui".into());
        s.messages = vec![
            Message::user_text("[TUI] first question"),
            Message::user_text("<environment_context>noise</environment_context>"),
            Message::user_text("second question"),
            Message::user_text(format!("[TUI] {marker}\nIt restarted.")),
            // How older daemons stored it: they renamed the chat.
            Message::user_text(format!(
                "{}[?] {marker}\nIt restarted.",
                compose_surface_switch_notice("?", "TUI")
            )),
        ];
        session::save(&config_dir, &s).unwrap();

        let mut legacy = session::Session::new(&model);
        legacy.workspace_root = Some("/tmp/project-b".into());
        legacy.updated_ms = s.updated_ms - 1;
        session::save(&config_dir, &legacy).unwrap();

        let listed = session::SessionIndex::new(&config_dir)
            .list(None, None)
            .unwrap();
        let got = listed.iter().find(|x| x.id == s.id).unwrap();
        assert_eq!(got.client_type.as_deref(), Some("tui"));
        assert_eq!(got.cwd.as_deref(), Some("/tmp/project-a/app"));
        assert_eq!(got.user_messages, Some(2));

        let got = listed.iter().find(|x| x.id == legacy.id).unwrap();
        assert_eq!(got.client_type, None);
        assert_eq!(got.cwd, None);
        assert_eq!(got.user_messages, Some(0));

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn list_sessions_groups_workspace_root_before_recency() {
        let config_dir = temp_config_dir("list-sessions-workspace-root-order");
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();

        let mut a_new = session::Session::new(&model);
        a_new.workspace_root = Some("/tmp/project-a".into());
        a_new.cwd = Some("/tmp/project-a/app".into());
        a_new.updated_ms = 300;

        let mut b_newest = session::Session::new(&model);
        b_newest.workspace_root = Some("/tmp/project-b".into());
        b_newest.cwd = Some("/tmp/project-b/app".into());
        b_newest.updated_ms = 400;

        let mut a_old = session::Session::new(&model);
        a_old.workspace_root = Some("/tmp/project-a".into());
        a_old.cwd = Some("/tmp/project-a/worker".into());
        a_old.updated_ms = 200;

        let mut b_old = session::Session::new(&model);
        b_old.workspace_root = Some("/tmp/project-b".into());
        b_old.cwd = Some("/tmp/project-b/worker".into());
        b_old.updated_ms = 100;

        for session in [&b_newest, &a_new, &a_old, &b_old] {
            session::save(&config_dir, session).unwrap();
        }

        let listed = session::SessionIndex::new(&config_dir)
            .list(None, None)
            .unwrap();
        let roots: Vec<&str> = listed
            .iter()
            .map(|session| session.workspace_root.as_deref().unwrap_or(""))
            .collect();
        let updated: Vec<i64> = listed
            .iter()
            .map(|session| session.updated_ms.unwrap_or_default())
            .collect();

        assert_eq!(
            roots,
            vec![
                "/tmp/project-a",
                "/tmp/project-a",
                "/tmp/project-b",
                "/tmp/project-b",
            ],
            "workspace roots should cluster together before recency ordering"
        );
        assert_eq!(updated, vec![300, 200, 400, 100]);

        let _ = std::fs::remove_dir_all(config_dir);
    }

    #[test]
    fn bind_workspace_rebinds_on_different_project() {
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
        let mut s = session::Session::new(&model);

        // First bind — unconditional.
        let tmp = std::env::temp_dir();
        s.bind_workspace(&tmp);
        let first_root = s.workspace_root.clone().unwrap();

        // Second bind to a different directory — must overwrite.
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
        s.bind_workspace(&home);
        let second_root = s.workspace_root.clone().unwrap();

        // If home and tmp resolve to different workspace roots, we must have rebound.
        // (They always will on a normal system; this guards the invariant.)
        if first_root != second_root {
            assert_eq!(
                s.cwd.as_deref(),
                Some(home.to_string_lossy().as_ref()),
                "cwd must update to the new project directory"
            );
        }

        // Bind to the same directory again — must NOT change cwd.
        let cwd_before = s.cwd.clone();
        let root_before = s.workspace_root.clone();
        s.bind_workspace(&home);
        assert_eq!(s.cwd, cwd_before, "same-project bind must be a no-op");
        assert_eq!(
            s.workspace_root, root_before,
            "same-project bind must be a no-op"
        );
    }

    #[test]
    fn bind_workspace_refreshes_cwd_within_same_workspace() {
        let model = ocean_protocol::Model::anthropic_claude_sonnet_4_6();
        let mut s = session::Session::new(&model);

        let repo = tempfile::tempdir().expect("tempdir");
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo.path())
            .status()
            .expect("git init");

        let sub_a = repo.path().join("a");
        let sub_b = repo.path().join("b");
        std::fs::create_dir_all(&sub_a).expect("create subdir a");
        std::fs::create_dir_all(&sub_b).expect("create subdir b");

        s.bind_workspace(&sub_a);
        let workspace_root = s.workspace_root.clone();

        s.bind_workspace(&sub_b);
        assert_eq!(
            s.workspace_root, workspace_root,
            "same-workspace bind must keep the workspace root"
        );
        assert_eq!(
            s.cwd.as_deref(),
            Some(sub_b.to_string_lossy().as_ref()),
            "same-workspace bind must refresh cwd to the latest launch directory"
        );
    }

    #[test]
    fn strip_data_url_prefix_returns_body_of_base64_data_url() {
        assert_eq!(strip_data_url_prefix("data:image/png;base64,AAAA"), "AAAA");
        assert_eq!(strip_data_url_prefix("data:;base64,"), "");
    }

    #[test]
    fn strip_data_url_prefix_leaves_plain_base64_unchanged() {
        assert_eq!(strip_data_url_prefix("AAAA"), "AAAA");
    }

    #[test]
    fn strip_data_url_prefix_leaves_non_base64_data_url_unchanged() {
        assert_eq!(
            strip_data_url_prefix("data:text/plain,hello"),
            "data:text/plain,hello"
        );
    }

    #[test]
    fn strip_data_url_prefix_leaves_non_data_string_containing_base64_unchanged() {
        assert_eq!(
            strip_data_url_prefix("image/png;base64,AAAA"),
            "image/png;base64,AAAA"
        );
    }
}

pub mod project_command;
pub mod project_instruction;
mod project_mcp;
pub use config::{ProjectCompatibility, ProjectSource};
pub use project_instruction::project_skill_markdown;
mod client_text;
mod system_prompt;

#[cfg(test)]
mod native_cli_tests {
    use super::*;
    struct SkipAll;
    #[async_trait::async_trait]
    impl PermissionPolicy for SkipAll {
        fn should_check(&self, _: &str, _: &serde_json::Value, _: bool) -> bool {
            false
        }
        async fn check(&self, _: &str, _: &serde_json::Value) -> ocean_runtime::PermissionDecision {
            panic!("native delegation must not request per-tool approval")
        }
    }
    fn model() -> Model {
        native("grok", "grok-4.6")
    }
    fn native(provider: &str, id: &str) -> Model {
        let mut model = Model::openai_compat(provider, id, "", 200_000, 16_384);
        model.api = "native-cli".into();
        model
    }
    struct Answer(Option<&'static str>, std::sync::atomic::AtomicUsize);
    #[async_trait::async_trait]
    impl PermissionPolicy for Answer {
        async fn check(
            &self,
            tool: &str,
            args: &serde_json::Value,
        ) -> ocean_runtime::PermissionDecision {
            assert_eq!(tool, "native_cli");
            assert_eq!(args["sandbox"], "enabled");
            assert!(args["launch_id"].as_str().is_some_and(|id| !id.is_empty()));
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match self.0 {
                None => ocean_runtime::PermissionDecision::Allow,
                Some(reason) => ocean_runtime::PermissionDecision::Deny {
                    reason: reason.into(),
                },
            }
        }
    }
    #[test]
    fn unsandboxed_native_cli_requires_explicit_skip_all() {
        let c = PromptControl::new(Arc::new(ocean_runtime::AllowAllPolicy));
        for provider in ["cursor", "antigravity"] {
            assert!(
                validate_native_cli_control(&native(provider, "auto"), &c, "/tmp")
                    .unwrap_err()
                    .to_string()
                    .contains("skip_all")
            );
        }
    }
    #[tokio::test]
    async fn sandboxed_grok_asks_once_instead_of_requiring_skip_all() {
        let allow = Arc::new(Answer(None, Default::default()));
        let c = PromptControl::new(allow.clone());
        assert!(validate_native_cli_control(&model(), &c, "/tmp").is_ok());
        approve_sandboxed_native_cli(&model(), &c, "/tmp")
            .await
            .unwrap();
        assert_eq!(allow.1.load(std::sync::atomic::Ordering::SeqCst), 1);
        let deny = PromptControl::new(Arc::new(Answer(Some("no"), Default::default())));
        let error = approve_sandboxed_native_cli(&model(), &deny, "/tmp")
            .await
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("native_cli_permission_denied"), "{error}");
        let token = CancellationToken::new();
        token.cancel();
        let cancelled = deny.clone().with_cancel(token);
        let error = approve_sandboxed_native_cli(&model(), &cancelled, "/tmp")
            .await
            .unwrap_err();
        assert_eq!(prompt_error_status(&error), (1, "cancelled"));
        // Skip-all never asks (its `check` panics), and unsandboxed routes are not asked here.
        let skip = PromptControl::new(Arc::new(SkipAll));
        approve_sandboxed_native_cli(&model(), &skip, "/tmp")
            .await
            .unwrap();
        approve_sandboxed_native_cli(&native("cursor", "auto"), &deny, "/tmp")
            .await
            .unwrap();
    }
    #[test]
    fn native_cli_requires_explicit_skip_all_and_rejects_narrowing() {
        let mut c = PromptControl::new(Arc::new(ocean_runtime::AllowAllPolicy));
        assert!(
            validate_native_cli_control(&native("cursor", "auto"), &c, "/tmp")
                .unwrap_err()
                .to_string()
                .contains("skip_all")
        );
        c.permission = Arc::new(SkipAll);
        assert!(validate_native_cli_control(&model(), &c, "/tmp").is_ok());
        c.tools_disabled = true;
        assert!(validate_native_cli_control(&model(), &c, "/tmp").is_err());
        c.tools_disabled = false;
        c.authorized_capabilities = Some(vec![]); // Room admission ceiling, even empty.
        assert!(validate_native_cli_control(&model(), &c, "/tmp").is_err());
        c.authorized_capabilities = None;
        c.strict_tool_allowlist = Some(vec!["read".into()]);
        assert!(validate_native_cli_control(&model(), &c, "/tmp").is_err());
        c.strict_tool_allowlist = None;
        c.tool_allowlist = Some(vec!["read".into()]);
        assert!(validate_native_cli_control(&model(), &c, "/tmp").is_err());
    }
    #[test]
    fn xai_model_id_selects_chat_transport_for_restricted_turn() {
        let mut env = ProviderEnv::default();
        env.vars
            .insert("XAI_API_KEY".into(), "synthetic-key".into());
        let control =
            PromptControl::new(Arc::new(SkipAll)).with_tool_allowlist(vec!["read".into()]);
        for (id, provider, api) in [
            ("xai/grok-4.7", ProviderId::Xai, "openai-completions"),
            ("grok-4.7", ProviderId::Grok, "native-cli"),
            ("grok/grok-4.7", ProviderId::Grok, "native-cli"),
        ] {
            env.vars.insert("OCEAN_MODEL".into(), id.into());
            let resolved = resolve_provider_config(&env).unwrap();
            assert_eq!(resolved.selection.provider, provider);
            assert_eq!(resolved.selection.model, "grok-4.7");
            let model = model_from_provider_config(&resolved).unwrap();
            assert_eq!(model.api, api);
            let result = validate_native_cli_control(&model, &control, "/tmp");
            if provider == ProviderId::Xai {
                assert_eq!(model.base_url, "https://api.x.ai/v1");
                assert!(result.is_ok());
            } else {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "native_cli_restricted_context_unsupported"
                );
            }
        }
    }

    #[test]
    fn native_cli_room_memory_is_rejected_even_with_skip_all() {
        struct Admission;
        impl RoomMemoryAdmission for Admission {
            fn admitted_room_key(&self) -> &str {
                "fixture-room"
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let factory =
            memory_tools::MemoryToolsFactory::open(&dir.path().join("memory.sqlite")).unwrap();
        let room = factory.admit_room(&Admission).unwrap();
        let c = PromptControl::new(Arc::new(SkipAll)).with_room_memory(room);
        assert!(validate_native_cli_control(&model(), &c, "/tmp")
            .unwrap_err()
            .to_string()
            .contains("restricted_context"));
    }
    #[test]
    fn native_cli_models_construct_the_native_transport() {
        for (spec, provider, model) in [
            ("grok/grok-4.6", "grok", "grok-4.6"),
            ("cursor/auto", "cursor", "auto"),
            ("antigravity", "antigravity", "auto"),
            ("antigravity/auto", "antigravity", "auto"),
            (
                "antigravity/gemini-4-hydrogen-medium",
                "antigravity",
                "gemini-4-hydrogen-medium",
            ),
        ] {
            let mut env = ocean_providers::ProviderEnv::default();
            env.vars.insert("OCEAN_MODEL".into(), spec.into());
            let config = ocean_providers::resolve_provider_config(&env).unwrap();
            let m = model_from_provider_config(&config).unwrap();
            assert_eq!(m.api, "native-cli");
            assert_eq!(m.provider, provider);
            assert_eq!(m.id, model);
        }
    }
}
