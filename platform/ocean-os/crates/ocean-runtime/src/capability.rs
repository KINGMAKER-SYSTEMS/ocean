//! Capability registry: the seam between the agent loop and its tool sources.
//!
//! The agent loop never builds tools directly. It asks a [`CapabilityRegistry`]
//! for the tools available to a session. The registry holds an ordered list of
//! [`CapabilityProvider`]s — sources of tools. The built-in toolset is just one
//! provider ([`BuiltinProvider`]); later, an MCP client and skill packs register
//! as additional providers behind the same trait. Nothing downstream of the
//! registry knows or cares where a tool came from.
//!
//! This is the abstraction the project's Goose-comparison audit calls for: tools
//! load *dynamically* through one seam instead of being hardcoded into the agent.
//! Adding a new tool source must never mean editing the agent loop or this crate
//! — the `ocean-mcp` crate, for example, depends on `ocean-runtime` and registers
//! its `McpServers`; this crate never depends back on it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use ocean_protocol::Content;
use serde_json::Value;

use crate::artifacts::{ArtifactStore, PinBudget, SharedArtifacts};
use crate::output_economy::{project, Filter};
use crate::output_meta::{OutputMeta, Recovery, RecoveryUnavailable, Truncation};
use crate::progress::ToolProgress;
use crate::source_outline;
use crate::tool_files::StoredFiles;
use crate::tools::bash::BashTool;
use crate::tools::default_tools;
use crate::tools::grep::{GrepTool, SearchEngine};
use crate::tools::read::ReadTool;
use crate::types::{AgentTool, AgentToolResult, ToolExecutionResult};

/// Shared, reference-counted tool handle. The loop and registry pass these
/// around; cloning is a cheap `Arc` bump.
pub type SharedTool = Arc<dyn AgentTool>;

const MAX_SESSION_TODOS: usize = 1_024;

/// In-memory todo-tool cache keyed by bound session id, with a soft bound at
/// [`MAX_SESSION_TODOS`] entries. When the map is at or above the bound and a
/// new session is requested, the least-recently-touched **empty** entry is
/// evicted — a session that still holds confirmed todo items is never silently
/// dropped. If every resident entry is non-empty the map grows temporarily;
/// once empty entries become available, the next insert reclaims them. This
/// guarantees the TUI tray cannot display a non-empty projection while the
/// corresponding daemon tool has been evicted.
#[derive(Default)]
struct SessionTodos {
    next_touch: u64,
    tools: std::collections::HashMap<String, (u64, Arc<crate::tools::todo::TodoTool>)>,
}

impl SessionTodos {
    fn get_or_insert(&mut self, session_id: &str) -> Arc<crate::tools::todo::TodoTool> {
        let touch = self.next_touch;
        self.next_touch = self.next_touch.wrapping_add(1);
        if let Some((last_touch, tool)) = self.tools.get_mut(session_id) {
            *last_touch = touch;
            return tool.clone();
        }
        // Soft bound: repeatedly evict the least-recently-touched *empty*
        // tools until we're under the bound or no empty candidate remains.
        // Non-empty entries are pinned; if all are non-empty the map can
        // grow temporarily.
        while self.tools.len() >= MAX_SESSION_TODOS {
            let candidate = self
                .tools
                .iter()
                .filter(|(_, (_, tool))| tool.is_empty())
                .min_by_key(|(_, (last_touch, _))| *last_touch)
                .map(|(id, _)| id.clone());
            match candidate {
                Some(oldest) => {
                    self.tools.remove(&oldest);
                }
                None => break,
            }
        }
        let tool: Arc<crate::tools::todo::TodoTool> = Arc::new(crate::tools::todo::TodoTool::new());
        self.tools
            .insert(session_id.to_string(), (touch, tool.clone()));
        tool
    }
}

const MAX_SESSION_STORES: usize = 128;
const MAX_SESSION_STORE_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone)]
struct SessionStoreBundle {
    snapshots: crate::tools::read::SharedSnapshots,
    artifacts: SharedArtifacts,
    noop_guard: crate::tools::hashline_edit::SharedNoopGuard,
}

impl SessionStoreBundle {
    fn new(
        artifact_ids: Arc<std::sync::atomic::AtomicU64>,
        artifact_state: Option<&std::path::Path>,
        session_id: &str,
    ) -> Self {
        Self {
            snapshots: Arc::new(std::sync::Mutex::new(
                ocean_hashline::SnapshotStore::default(),
            )),
            artifacts: Arc::new(std::sync::Mutex::new(match artifact_state {
                Some(root) => {
                    ArtifactStore::with_id_counter(artifact_ids).with_durable(root, session_id)
                }
                None => ArtifactStore::with_id_counter(artifact_ids),
            })),
            noop_guard: Arc::new(std::sync::Mutex::new(
                ocean_hashline::NoopLoopGuard::default(),
            )),
        }
    }
}

impl SessionStoreBundle {
    fn is_idle(&self) -> bool {
        Arc::strong_count(&self.snapshots) == 1
            && Arc::strong_count(&self.artifacts) == 1
            && Arc::strong_count(&self.noop_guard) == 1
    }

    fn total_bytes(&self) -> usize {
        // Never block the provider on an executing tool (which may hold more
        // than one store lock). Busy/poisoned stores conservatively trigger
        // pressure; active handles still prevent their eviction.
        let snapshots = self.snapshots.try_lock().map(|s| s.total_bytes());
        let artifacts = self.artifacts.try_lock().map(|s| s.total_bytes());
        let guard = self.noop_guard.try_lock().map(|s| s.total_bytes());
        match (snapshots, artifacts, guard) {
            (Ok(s), Ok(a), Ok(g)) => s.saturating_add(a).saturating_add(g),
            _ => usize::MAX,
        }
    }
}

/// LRU cache of reconstructible session state. Limits are maintained on every
/// acquisition, including cache hits, so growth through shared tool handles is
/// observed next turn. Active bundles are never detached: limits are soft while
/// turns hold handles, and the next acquisition reclaims released bundles.
/// Byte accounting covers retained text/path payload, not allocator overhead.
struct SessionStores {
    entries: std::collections::HashMap<String, SessionStoreBundle>,
    /// Oldest first; avoids a wrapping timestamp and ties in LRU ordering.
    recency: std::collections::VecDeque<String>,
    max_sessions: usize,
    max_bytes: usize,
    artifact_ids: Arc<std::sync::atomic::AtomicU64>,
    /// Private runtime-owned root for durable session artifacts. `None` keeps
    /// every store ephemeral (direct callers, artifact-disabled profiles).
    artifact_state: Option<PathBuf>,
    last_artifact_sweep: Option<std::time::Instant>,
}

impl Default for SessionStores {
    fn default() -> Self {
        Self {
            entries: std::collections::HashMap::new(),
            recency: std::collections::VecDeque::new(),
            max_sessions: MAX_SESSION_STORES,
            max_bytes: MAX_SESSION_STORE_BYTES,
            artifact_ids: Arc::default(),
            artifact_state: None,
            last_artifact_sweep: None,
        }
    }
}

impl SessionStores {
    fn get_or_insert(&mut self, session_id: &str) -> SessionStoreBundle {
        // Touch before pruning, preferring other idle sessions over this one.
        if let Some(pos) = self.recency.iter().position(|id| id == session_id) {
            self.recency.remove(pos);
            self.recency.push_back(session_id.to_owned());
        }
        loop {
            let extra = usize::from(!self.entries.contains_key(session_id));
            let bytes = self.entries.values().fold(0usize, |total, bundle| {
                total.saturating_add(bundle.total_bytes())
            });
            if self.entries.len() + extra <= self.max_sessions && bytes <= self.max_bytes {
                break;
            }
            let candidate = self
                .recency
                .iter()
                .position(|id| self.entries[id].is_idle());
            let Some(pos) = candidate else { break };
            let id = self.recency.remove(pos).expect("session recency missing");
            self.entries.remove(&id);
        }
        if !self.entries.contains_key(session_id) {
            self.entries.insert(
                session_id.to_owned(),
                SessionStoreBundle::new(
                    self.artifact_ids.clone(),
                    self.artifact_state.as_deref(),
                    session_id,
                ),
            );
            self.recency.push_back(session_id.to_owned());
        }
        self.entries[session_id].clone()
    }
}

/// Per-turn context a provider may use to decide which tools to offer.
///
/// `AgentTool::execute` itself takes no context (tools resolve cwd from the
/// process and permissions are gated separately on `AgentConfig`), so this is
/// *only* a selection hint: a provider can vary its toolset by workspace or
/// session. Kept deliberately small; grow it (room id,
/// selected skills) rather than inventing a parallel context type.
#[derive(Clone)]
pub struct SessionContext {
    /// Working directory for this turn.
    pub cwd: PathBuf,
    /// Session id, when the turn belongs to a known session.
    pub session_id: Option<String>,
    /// Hashline-edit harness capability (W1 / harness profiles). When true, the
    /// builtin `read` emits a `[path#HASH]` content tag + records a session
    /// snapshot, and a `hashline_edit` tool is offered. Off for lean surfaces
    /// (web/voice) so their tool contract is unchanged. Resolved per-turn from
    /// the daemon's `HarnessProfile`.
    pub hashline: bool,
    /// Whether `lsp` and read-only structural query tools may be offered.
    /// False for voice, whose spoken replies cannot carry definitions,
    /// references, or diagnostics (TASK-26). Defaults true so every existing
    /// construction keeps today's behavior.
    pub code_intelligence: bool,
    /// This client presents exact structural previews for explicit approval.
    pub structural_edits: bool,
    /// Artifact-spill harness capability (W3 / harness profiles). When true,
    /// every tool's oversized text output is truncated for the model with an
    /// explicit notice and the full output is spilled to the session artifact
    /// store, readable back via `read artifact://<id>`; `read` also gains
    /// `artifact://` resolution. Enabled for TUI/ACP/CLI/web daemon turns and
    /// off for voice; direct legacy callers default off. Resolved per-turn from
    /// the daemon's effective `HarnessProfile`.
    pub artifacts: bool,
    /// Minimizer M2c command-output-minimization gate. Defaults OFF for direct
    /// callers; daemon turns thread it from `HarnessProfile` (`Factory`, `Cli`,
    /// and `Tui` enable it unless `OCEAN_COMMAND_MINIMIZATION` disables it).
    /// When true together with `artifacts` and a bound session store, the
    /// built-in `bash` offers the additive explicitly tokenized `argv` mode and
    /// eligible direct-argv results may receive a provider-only minimized
    /// projection with a turn-pinned `read artifact://<id>` recovery footer.
    /// Live events, checkpoints, and saved session history always keep the raw
    /// tool text.
    pub command_output_minimization: bool,
    /// The model's context window in tokens, when known. Tools with elastic
    /// output (browser page reads) size it to this.
    pub context_window: Option<u32>,
    /// What this chat sends to a model stays on its owner's own computers. A tool that
    /// asks models itself has to pass it on.
    pub local_only: bool,
    /// What `read` can open by an address besides artifacts, such as `skill://`.
    pub resources: crate::tools::resource_uri::ResourceRegistry,
    /// Set when this chat can have jobs. `jobs` is offered then, `wait_for` too if the
    /// chat can wait, and `bash` runs its commands as jobs if this turn may have some.
    pub jobs: Option<Arc<dyn crate::jobs::JobHost>>,
}

impl std::fmt::Debug for SessionContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionContext")
            .field("cwd", &self.cwd)
            .field("session_id", &self.session_id)
            .field("hashline", &self.hashline)
            .field("artifacts", &self.artifacts)
            .field("code_intelligence", &self.code_intelligence)
            .field(
                "command_output_minimization",
                &self.command_output_minimization,
            )
            .field("context_window", &self.context_window)
            .field("local_only", &self.local_only)
            .field("resources", &self.resources)
            .field("jobs", &self.jobs.is_some())
            .finish()
    }
}

impl SessionContext {
    /// Whether this turn may use minimizer M2: the gate itself plus the
    /// artifact capability and a bound session (the recovery store is keyed
    /// by session). Minimization can never produce an unrecoverable rewrite.
    fn minimization_enabled(&self) -> bool {
        self.command_output_minimization && self.artifacts && self.session_id.is_some()
    }
}

/// Manual impl because `code_intelligence` must default TRUE: the derived
/// `Default` would hand every `SessionContext::default()` caller `false` and
/// silently strip the `lsp` tool from direct/legacy paths — the exact
/// contract violation codex flagged on #330. Harness gates (`hashline`,
/// `artifacts`) stay default-off: they are daemon-granted capabilities, not
/// baseline behavior.
impl Default for SessionContext {
    fn default() -> Self {
        Self {
            cwd: PathBuf::new(),
            session_id: None,
            hashline: false,
            code_intelligence: true,
            artifacts: false,
            structural_edits: false,
            command_output_minimization: false,
            context_window: None,
            local_only: false,
            resources: Default::default(),
            jobs: None,
        }
    }
}

/// Coarse health of a capability provider, surfaced for diagnostics.
///
/// Built-ins are always [`Ready`](ProviderHealth::Ready). A remote provider
/// (e.g. an MCP server) reports [`Degraded`](ProviderHealth::Degraded) when it
/// is reachable but partial, or [`Unavailable`](ProviderHealth::Unavailable)
/// when its tools can't be served.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderHealth {
    Ready,
    Degraded,
    Unavailable,
}

/// A source of tools for the agent.
///
/// **Caching is the provider's responsibility, not the registry's.** Built-ins
/// hold their `Vec` and clone it (cheap `Arc` bumps). A remote provider must
/// cache its discovered toolset internally and refresh on its own signals, so
/// that `tools()` stays cheap enough to call once per turn and never blocks the
/// turn on a live network/process handshake.
#[async_trait]
pub trait CapabilityProvider: Send + Sync {
    /// Stable identifier for this provider, used in diagnostics and dedup
    /// warnings (e.g. `"builtin"`, `"mcp"`).
    fn id(&self) -> &str;

    /// Tools this provider offers for the given session context.
    ///
    /// Must be cheap — it is called once at the start of every turn. Do any
    /// network/process work behind an internal cache.
    async fn tools(&self, ctx: &SessionContext) -> Vec<SharedTool>;

    /// Coarse health for diagnostics. Defaults to [`ProviderHealth::Ready`].
    async fn health(&self) -> ProviderHealth {
        ProviderHealth::Ready
    }

    /// Whether this provider's tools may be left out of the request, on routes
    /// with little room, while it reports [`ProviderHealth::Unavailable`]. Off by
    /// default: a server that is down for a moment must not lose its tools.
    fn omit_when_unavailable(&self) -> bool {
        false
    }

    /// The session-scoped artifact store this provider owns, if any (W3). The
    /// [`CapabilityRegistry`] asks each provider for one so it can wrap the whole
    /// merged toolset (built-ins + MCP) in a spill decorator sharing exactly the
    /// store `read` resolves `artifact://` against. Only [`BuiltinProvider`] owns
    /// a store; every other provider returns `None` (the default) and the
    /// registry uses the first store offered.
    fn artifacts_store(&self, _session_id: &str) -> Option<SharedArtifacts> {
        None
    }

    /// The store of what `read` has shown this session, if this provider owns one.
    fn snapshots_store(&self, _session_id: &str) -> Option<crate::tools::read::SharedSnapshots> {
        None
    }
}

/// The built-in toolset, wrapped as a [`CapabilityProvider`].
///
/// Constructs the built-in tool templates once via [`default_tools`] and clones
/// them on each `tools()` call. Stateful tools are rebound to their declared
/// scope so separate sessions cannot observe one another's memory.
pub struct BuiltinProvider {
    tools: Vec<SharedTool>,
    search_engine: SearchEngine,
    /// Snapshot, artifact and no-op state share one eviction lifetime. Active
    /// tool handles pin the whole bundle to avoid splitting session identity.
    session_stores: std::sync::Mutex<SessionStores>,
    /// In-memory todo tools keyed by bound session. The Files tray projects the
    /// same tool effects, so retaining this handle makes cross-turn pinning real
    /// instead of displaying items the next turn cannot complete.
    todos: std::sync::Mutex<SessionTodos>,
}

impl BuiltinProvider {
    pub fn new() -> Self {
        Self::with_stores(SessionStores::default())
    }

    /// Built-ins whose artifact-enabled bound sessions recover their exact
    /// spilled bytes from private durable state under `artifact_state` across
    /// runtime restarts. Direct callers of [`new`](Self::new) keep ephemeral
    /// stores; an artifact-disabled profile never touches the root.
    pub fn with_artifact_state(artifact_state: impl Into<PathBuf>) -> Self {
        Self::with_stores(SessionStores {
            artifact_state: Some(artifact_state.into()),
            ..SessionStores::default()
        })
    }

    fn with_stores(stores: SessionStores) -> Self {
        Self {
            tools: default_tools(),
            search_engine: SearchEngine::default(),
            session_stores: std::sync::Mutex::new(stores),
            todos: std::sync::Mutex::new(SessionTodos::default()),
        }
    }

    /// Choose what does the searching for the `grep` tool.
    pub fn with_search_engine(mut self, engine: SearchEngine) -> Self {
        self.search_engine = engine;
        for tool in &mut self.tools {
            if tool.name() == "grep" {
                *tool = Arc::new(GrepTool::new().with_engine(engine));
            }
        }
        self
    }

    /// Get-or-create the snapshot store for a session (W1 hashline).
    fn snapshots_for(&self, session_id: &str) -> crate::tools::read::SharedSnapshots {
        self.stores_for(session_id).snapshots
    }

    /// Get-or-create the artifact spill store for a session (W3).
    fn artifacts_for(&self, session_id: &str) -> SharedArtifacts {
        let mut stores = self.session_stores.lock().expect("session stores poisoned");
        if let Some(root) = &stores.artifact_state {
            if stores
                .last_artifact_sweep
                .is_none_or(|last| last.elapsed() >= std::time::Duration::from_secs(60 * 60))
            {
                if let Err(error) = crate::artifacts::sweep_expired_artifacts(root, session_id) {
                    tracing::warn!(%error, "artifact retention sweep failed");
                }
                stores.last_artifact_sweep = Some(std::time::Instant::now());
            }
        }
        stores.get_or_insert(session_id).artifacts
    }

    /// The private durable artifact root, when this provider has one.
    fn artifact_state(&self) -> Option<PathBuf> {
        self.session_stores
            .lock()
            .expect("session stores poisoned")
            .artifact_state
            .clone()
    }

    /// Get-or-create the no-op loop guard for a session.
    fn noop_guard_for(&self, session_id: &str) -> crate::tools::hashline_edit::SharedNoopGuard {
        self.stores_for(session_id).noop_guard
    }

    fn stores_for(&self, session_id: &str) -> SessionStoreBundle {
        self.session_stores
            .lock()
            .expect("session stores poisoned")
            .get_or_insert(session_id)
    }

    /// Get-or-create the todo tool for one bound session. Returns a typed
    /// Arc<TodoTool> so the soft-eviction scanner can call is_empty() without
    /// an extra downcast. The caller coerces to SharedTool as needed.
    fn todo_for(&self, session_id: &str) -> Arc<crate::tools::todo::TodoTool> {
        self.todos
            .lock()
            .expect("todo tools map poisoned")
            .get_or_insert(session_id)
    }
}

impl Default for BuiltinProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl CapabilityProvider for BuiltinProvider {
    fn id(&self) -> &str {
        "builtin"
    }

    /// The built-in provider owns the session artifact stores (W3); the registry
    /// wraps the merged toolset in a spill decorator sharing this exact store.
    fn artifacts_store(&self, session_id: &str) -> Option<SharedArtifacts> {
        Some(self.artifacts_for(session_id))
    }

    fn snapshots_store(&self, session_id: &str) -> Option<crate::tools::read::SharedSnapshots> {
        Some(self.snapshots_for(session_id))
    }

    async fn tools(&self, ctx: &SessionContext) -> Vec<SharedTool> {
        let mut tools = self.tools.clone();
        // A bound session gets one in-memory todo list across its turns so the
        // Files-sidebar pin and the executable tool share the same state.
        // Unbound/ad-hoc runs keep isolated fresh lists.
        for tool in &mut tools {
            if tool.name() == "todo" {
                *tool = ctx.session_id.as_deref().map_or_else(
                    || Arc::new(crate::tools::todo::TodoTool::new()) as SharedTool,
                    |session_id| self.todo_for(session_id) as SharedTool,
                );
            }
        }
        // Session-scoped rebinds: a few built-ins must key shared daemon state on
        // the session the daemon resolves against, so they're rebuilt per-turn
        // with this turn's authoritative session id (never a model-supplied one).
        // `default_tools()` provides unbound instances for ad-hoc/test paths.
        //
        // - OCEAN-60: `component_wait` keys its wait registry on the session the
        //   daemon resolves component events against.
        // - OCEAN-271: `slack_canvas` keys its bridge-fulfillment lookup on the
        //   session the daemon stored the fetched content under, so a `read`
        //   surfaces real content instead of `pending_bridge`.
        if let Some(session_id) = &ctx.session_id {
            let snapshots = self.snapshots_for(session_id);
            if let Ok(mut store) = snapshots.lock() {
                store.resolve_in(&ctx.cwd);
            }
            for tool in tools.iter_mut() {
                match tool.name() {
                    "component_wait" => {
                        *tool = Arc::new(crate::tools::component::ComponentWaitTool::for_session(
                            Some(session_id.clone()),
                        ));
                    }
                    "slack_canvas" => {
                        *tool = Arc::new(crate::tools::slack_canvas::SlackCanvasTool::for_session(
                            Some(session_id.clone()),
                        ));
                    }
                    "bash" => {
                        let mut bash =
                            BashTool::for_cwd(ctx.cwd.clone()).with_session(session_id.clone());
                        if ctx.artifacts {
                            bash = bash.with_artifacts(self.artifacts_for(session_id));
                        }
                        if let Some(jobs) = ctx.jobs.as_ref().filter(|jobs| jobs.runs_commands()) {
                            bash = bash.with_jobs(jobs.clone());
                        }
                        // Minimizer M2: the additive argv mode is offered only
                        // under the default-off minimization gate, so every
                        // other turn keeps the exact legacy schema.
                        *tool = Arc::new(if ctx.minimization_enabled() {
                            bash.with_argv_mode()
                        } else {
                            bash
                        });
                    }
                    "read" => {
                        // `read` records snapshots into the session store. Only the
                        // hashline profile tags its output.
                        let mut read =
                            ReadTool::for_cwd_with_snapshots(ctx.cwd.clone(), snapshots.clone());
                        if !ctx.hashline {
                            read = read.without_tag();
                        }
                        // Artifact-spill profile: bind the session store so
                        // `read artifact://<id>` resolves spilled outputs. Same
                        // store the spill decorator writes into. Independent of
                        // the hashline flag. With a durable root the binding
                        // also recovers the session's retained bytes after a
                        // restart.
                        if ctx.artifacts {
                            read = match self.artifact_state() {
                                Some(root) => read.with_resources(
                                    crate::tools::artifact_resource::registry_with_recovery(
                                        self.artifacts_for(session_id),
                                        &root,
                                        session_id,
                                    ),
                                ),
                                None => read.with_artifacts(self.artifacts_for(session_id)),
                            };
                        }
                        *tool = Arc::new(read.with_more_resources(&ctx.resources));
                    }
                    "write" => {
                        *tool = Arc::new(
                            crate::tools::write::WriteTool::for_cwd(ctx.cwd.clone())
                                .with_snapshots(snapshots.clone()),
                        );
                    }
                    "edit" => {
                        *tool = Arc::new(
                            crate::tools::edit::EditTool::for_cwd(ctx.cwd.clone())
                                .with_snapshots(snapshots.clone()),
                        );
                    }
                    "ls" => {
                        let mut bound = crate::tools::ls::LsTool::for_cwd(ctx.cwd.clone());
                        if ctx.artifacts {
                            bound = bound.with_artifacts(self.artifacts_for(session_id));
                        }
                        *tool = Arc::new(bound);
                    }
                    "web_fetch" => {
                        // Same session store the spill decorator and `read`
                        // use, including its durable recovery. Only a bound,
                        // artifact-enabled session binds storage; disabled or
                        // unbound turns keep the unbound default.
                        if ctx.artifacts {
                            let bound = crate::tools::web_fetch::WebFetchTool::new()
                                .with_artifacts(self.artifacts_for(session_id));
                            *tool = Arc::new(bound);
                        }
                    }
                    "grep" => {
                        let mut bound =
                            GrepTool::for_cwd(ctx.cwd.clone()).with_engine(self.search_engine);
                        if ctx.artifacts {
                            bound = bound.with_artifacts(self.artifacts_for(session_id));
                        }
                        *tool = Arc::new(bound);
                    }
                    "glob" => {
                        let mut bound = crate::tools::glob_tool::GlobTool::for_cwd(ctx.cwd.clone());
                        if ctx.artifacts {
                            bound = bound.with_artifacts(self.artifacts_for(session_id));
                        }
                        *tool = Arc::new(bound);
                    }
                    _ => {}
                }
            }
            if let Some(jobs) = ctx.jobs.as_ref().filter(|jobs| jobs.are_there()) {
                tools.push(Arc::new(crate::tools::jobs::JobsTool::new(jobs.clone())));
                if !jobs.waits().is_empty() {
                    let cwd = ctx.cwd.clone();
                    let wait_for = crate::tools::wait_for::WaitForTool::new(jobs.clone(), cwd);
                    tools.push(Arc::new(wait_for));
                }
            }
            // Hashline profile: offer the content-anchored edit tool, sharing the
            // same session snapshot store `read` records into.
            if ctx.hashline {
                tools.push(Arc::new(
                    crate::tools::hashline_edit::HashlineEditTool::new(
                        Some(ctx.cwd.clone()),
                        snapshots,
                        self.noop_guard_for(session_id),
                    ),
                ));
            }
        }
        if ctx.session_id.is_some() && ctx.code_intelligence && ctx.cwd.is_absolute() {
            tools.extend(crate::tools::ast_edit::for_turn(
                ctx.cwd.clone(),
                ctx.structural_edits,
            ));
        }
        tools
    }
}

/// Ordered set of capability providers, flattened per session.
///
/// Providers are consulted in order. The first provider to claim a tool name
/// wins; later providers offering the same name are dropped with a warning.
/// Because built-ins are registered first, they can never be shadowed by a later
/// provider (an MCP server can't override `bash`).
pub struct CapabilityRegistry {
    providers: Vec<Arc<dyn CapabilityProvider>>,
}

impl std::fmt::Debug for CapabilityRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `dyn CapabilityProvider` isn't Debug; list provider ids instead.
        f.debug_struct("CapabilityRegistry")
            .field(
                "providers",
                &self.providers.iter().map(|p| p.id()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl CapabilityRegistry {
    /// Build a registry from an ordered list of providers. Order is significant:
    /// earlier providers win name collisions. Put built-ins first.
    pub fn new(providers: Vec<Arc<dyn CapabilityProvider>>) -> Self {
        Self { providers }
    }

    /// Convenience constructor: built-in tools only. Equivalent to the old
    /// `default_tools()` path, for the daemon's default and for tests.
    pub fn builtin_only() -> Self {
        Self::new(vec![Arc::new(BuiltinProvider::new())])
    }

    /// The registered providers, in order.
    pub fn providers(&self) -> &[Arc<dyn CapabilityProvider>] {
        &self.providers
    }

    /// Names of tools that cannot work right now and whose provider agrees to
    /// leave them out ([`CapabilityProvider::omit_when_unavailable`]). They stay
    /// registered; the caller decides whether to send them.
    pub async fn unavailable_tool_names(&self, ctx: &SessionContext) -> HashSet<String> {
        let mut names = HashSet::new();
        for provider in &self.providers {
            if provider.omit_when_unavailable()
                && provider.health().await == ProviderHealth::Unavailable
            {
                let tools = provider.tools(ctx).await;
                names.extend(tools.iter().map(|tool| tool.name().to_string()));
            }
        }
        names
    }

    /// The store that `read artifact://` resolves against for this session: that
    /// of the first provider that owns one. `None` when the turn has artifacts
    /// off or no session.
    pub fn artifacts_for(&self, ctx: &SessionContext) -> Option<SharedArtifacts> {
        let session_id = ctx.session_id.as_deref().filter(|_| ctx.artifacts)?;
        self.providers
            .iter()
            .find_map(|provider| provider.artifacts_store(session_id))
    }

    /// Where `read` notes the lines that it shows this session. Lines that a model
    /// gets in another way belong there too, so that a hashline edit accepts them.
    pub fn snapshots_for(&self, session_id: &str) -> Option<crate::tools::read::SharedSnapshots> {
        self.providers
            .iter()
            .find_map(|provider| provider.snapshots_store(session_id))
    }

    /// Flatten all providers' tools for this session, deduped by name
    /// (first-wins). The result is guaranteed to have unique tool names — the
    /// invariant the agent loop's dispatch map relies on.
    pub async fn tools_for_session(&self, ctx: &SessionContext) -> Vec<SharedTool> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut out: Vec<SharedTool> = Vec::new();
        for provider in &self.providers {
            for tool in provider.tools(ctx).await {
                let name = tool.name().to_string();
                if seen.insert(name.clone()) {
                    out.push(tool);
                } else {
                    tracing::warn!(
                        tool = %name,
                        provider = %provider.id(),
                        "duplicate tool name; keeping earlier provider's tool"
                    );
                }
            }
        }
        // W3 — output-meta + artifact spill. When the turn's artifact capability
        // is on, wrap EVERY merged tool (built-ins + MCP) in a `SpillingTool`
        // decorator that truncates oversized text output with a notice and spills
        // the full output to the session store. Off (or no session / no store) →
        // the toolset is returned byte-for-byte unchanged.
        if let Some(store) = self.artifacts_for(ctx) {
            // Minimizer M2 (default-off gate): one per-turn pin budget
            // shared by this turn's wrappers. Only the surviving
            // built-in argv-mode `BashTool` receives the policy.
            let budget = ctx.minimization_enabled().then(PinBudget::default);
            out = out
                .into_iter()
                .map(|t| {
                    let spill = match &budget {
                        Some(budget) if is_builtin_argv_bash(&t) => {
                            SpillingTool::with_command_minimization(
                                t,
                                store.clone(),
                                budget.clone(),
                            )
                        }
                        _ => SpillingTool::new(t, store.clone()),
                    };
                    let spill = spill.with_outlines(&ctx.cwd);
                    Arc::new(spill) as SharedTool
                })
                .collect();
        }
        out
    }
}

/// `tool` as the runtime's own built-in `T`. A downcast (not a name or
/// provider-id check) so an MCP/plugin tool that happens to be called `bash` can
/// never receive what is meant for the built-in one.
fn builtin<T: 'static>(tool: &SharedTool) -> Option<&T> {
    let any: &dyn std::any::Any = tool.as_ref();
    any.downcast_ref()
}

/// The `result` that a call of `tool` gave in an earlier turn, as a request of that turn
/// showed it. Runs nothing. A saved chat has every result as it was before it was
/// minimized; one that was too long is already cut there.
pub fn show_again(tool: &SharedTool, args: &Value, result: AgentToolResult) -> ToolExecutionResult {
    match builtin::<SpillingTool>(tool) {
        Some(tool) => tool.minimize(tool.filter(args), result),
        None => ToolExecutionResult::plain(result),
    }
}

/// Whether `tool` is the built-in `bash` with argv mode enabled.
fn is_builtin_argv_bash(tool: &SharedTool) -> bool {
    builtin(tool).is_some_and(BashTool::argv_mode)
}

/// Byte threshold above which a single tool-result text block is spilled to an
/// artifact (W3). ~24 KB — well below the transcript cap in the agent loop, so a
/// spilled result is small enough that the model reasons over the HEAD + notice
/// while the full bytes stay one `read artifact://<id>` away. Bytes ≈ characters
/// for the ASCII-heavy tool output this fires on.
pub const SPILL_THRESHOLD_BYTES: usize = 24_000;

/// Bytes of the HEAD kept in-context when a text block is spilled (W3). The cut
/// is backed up to the last line boundary so the model never sees a half-line;
/// when the first line alone is over budget nothing is shown and the
/// continuation stays at line 1.
pub const SPILL_HEAD_BYTES: usize = 16_000;

/// A [`SharedTool`] decorator that spills oversized text output to a session
/// artifact store (W3 output-meta + artifact spill).
///
/// It forwards every part of the tool contract (name, label, description,
/// parameters, permission, execute) to the inner tool, then post-processes the
/// result: any text block over [`SPILL_THRESHOLD_BYTES`] is replaced with its
/// HEAD (cut at a line boundary) plus a truncation notice stating the shown
/// range and the `read artifact://<id>` handle for the full output, which is
/// `put` into the store. Files beside the content go into the same store and are
/// named after it. Under-threshold blocks, non-text blocks, `details`,
/// `terminate`, and `side_effects` pass through untouched — so with the same
/// input a small result is byte-identical to the undecorated tool.
///
/// Minimizer M2 extends this one wrapper (rather than stacking a second one)
/// with an optional command-minimization policy that only the registry
/// attaches, only to the built-in argv-mode `bash`, only under the default-off
/// gate. Its fixed order in [`AgentTool::execute_reporting`] is: execute the
/// inner tool exactly once; preserve the artifact-read bypass; if any text
/// block exceeds [`SPILL_THRESHOLD_BYTES`] perform only today's spill; otherwise
/// attempt a sealed provider-only projection. The ordinary result is never
/// changed by the policy.
pub struct SpillingTool {
    inner: SharedTool,
    store: SharedArtifacts,
    /// Minimizer M2 policy: the per-turn pin budget. `None` = plain spill.
    minimization: Option<PinBudget>,
    /// The turn's folder, for a tool that can print a source file. A print that
    /// had to be cut then ends with the outline of the file.
    outlines: Option<PathBuf>,
}

impl SpillingTool {
    pub fn new(inner: SharedTool, store: SharedArtifacts) -> Self {
        Self {
            inner,
            store,
            minimization: None,
            outlines: None,
        }
    }

    fn with_outlines(mut self, cwd: &Path) -> Self {
        let prints = builtin::<ReadTool>(&self.inner).is_some()
            || builtin::<BashTool>(&self.inner).is_some();
        self.outlines = prints.then(|| cwd.to_owned());
        self
    }

    /// Crate-private: the registry attaches the policy only to the built-in
    /// argv-mode `BashTool` (see [`is_builtin_argv_bash`]).
    pub(crate) fn with_command_minimization(
        inner: SharedTool,
        store: SharedArtifacts,
        budget: PinBudget,
    ) -> Self {
        Self {
            inner,
            store,
            minimization: Some(budget),
            outlines: None,
        }
    }

    /// Spill one oversized text block: `put` the full text and return the HEAD +
    /// notice. `tool` names the producing tool (recorded on the artifact).
    ///
    /// Returns the model-visible text and the [`OutputMeta`] describing it. The
    /// HEAD cut is a *head* window: lines 1..=N of the source are shown (1-based,
    /// [`str::lines`]), the end is omitted, and `next_offset` is the first line
    /// not shown. When the store is unavailable the model still gets the bounded
    /// HEAD, the metadata says recovery is unavailable and why, and the footer
    /// says so instead of promising an artifact that does not exist.
    ///
    /// The window keeps only whole lines, so every line it counts as shown is
    /// really on screen. A first line longer than the byte budget is never
    /// split into a misleading prefix: nothing is shown, `next_offset` is 1 and
    /// the notice says the first line alone is over budget.
    fn spill_text(&self, tool: &str, text: String) -> (String, OutputMeta) {
        // Whole lines that fit the byte budget, ending before the first one
        // that does not. Backing the byte cut up to the previous newline keeps
        // the cut on a char boundary too, because every `\n` is one byte.
        let mut head_end = SPILL_HEAD_BYTES.min(text.len());
        while head_end > 0 && !text.is_char_boundary(head_end) {
            head_end -= 1;
        }
        if let Some(nl) = text[..head_end].rfind('\n') {
            head_end = nl + 1; // keep the newline so the head ends cleanly
        } else if text.contains('\n') || text.len() > SPILL_HEAD_BYTES {
            // No whole line fits: the first line alone is over budget.
            head_end = 0;
        }
        let head = text[..head_end].to_string();
        let shown_lines = head.lines().count();
        let total_lines = text.lines().count();
        let total_bytes = text.len();
        let first_line_over_budget = head_end == 0 && !text.is_empty();

        let recovery = match self.store.lock() {
            Ok(mut store) => Recovery::Artifact {
                id: store.put(tool, text),
            },
            // Store poisoned: bound the preview anyway, but say plainly that
            // the full output was not kept.
            Err(_) => Recovery::Unavailable {
                reason: RecoveryUnavailable::StoreUnavailable,
            },
        };
        let meta = OutputMeta::truncated(Truncation::head(
            shown_lines,
            total_lines,
            total_bytes,
            recovery.clone(),
        ));
        let recovery_text = match &recovery {
            Recovery::Artifact { id } => format!("full output: read artifact://{id}"),
            Recovery::Unavailable { reason } => {
                format!("full output unavailable ({})", reason.as_str())
            }
        };
        let shown_text = if first_line_over_budget {
            "nothing".to_string()
        } else {
            format!("lines 1-{shown_lines}")
        };
        (
            format!(
                "{head}\n[output truncated: showing {shown_text} of {total_lines} · \
                 {recovery_text}]"
            ),
            meta,
        )
    }
}

#[async_trait]
impl AgentTool for SpillingTool {
    fn places(&self, args: &Value) -> Vec<PathBuf> {
        self.inner.places(args)
    }
    fn execute_timeout(&self, args: &Value) -> std::time::Duration {
        self.inner.execute_timeout(args)
    }

    fn name(&self) -> &str {
        self.inner.name()
    }
    fn label(&self) -> &str {
        self.inner.label()
    }
    fn description(&self) -> &str {
        self.inner.description()
    }
    fn parameters(&self) -> Value {
        self.inner.parameters()
    }
    fn requires_permission(&self) -> bool {
        self.inner.requires_permission()
    }
    fn permission_for(&self, args: &Value) -> Option<String> {
        self.inner.permission_for(args)
    }
    fn explicit_permission_preview(&self, args: &Value) -> Result<Option<Value>, String> {
        self.inner.explicit_permission_preview(args)
    }
    /// Forwarded (M2 design §3.6). The wrapper hid it before, so a read-only
    /// `Shared` tool was batched as `Exclusive` whenever artifact spill was
    /// on — the same tool ran concurrently without artifacts and serially
    /// with them. Spilling is per-result and the store is lock-guarded, so
    /// concurrent spills are safe.
    fn concurrency(&self) -> crate::types::Concurrency {
        self.inner.concurrency()
    }
    fn concurrency_for(&self, args: &Value) -> crate::types::Concurrency {
        self.inner.concurrency_for(args)
    }
    fn writes_files(&self) -> bool {
        self.inner.writes_files()
    }
    fn writes_files_for(&self, args: &Value) -> bool {
        self.inner.writes_files_for(args)
    }
    async fn execute(&self, tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        // Direct callers never see a projection; dropping it releases the pin.
        self.execute_for_run(tool_call_id, args)
            .await
            .map(ToolExecutionResult::into_result)
    }
    async fn execute_for_run(
        &self,
        tool_call_id: &str,
        args: Value,
    ) -> Result<ToolExecutionResult, String> {
        self.execute_reporting(tool_call_id, args, ToolProgress::default())
            .await
    }
    async fn execute_reporting(
        &self,
        tool_call_id: &str,
        args: Value,
        progress: ToolProgress,
    ) -> Result<ToolExecutionResult, String> {
        let cwd = self.outlines.as_deref();
        let printed =
            cwd.and_then(|cwd| source_outline::printed_file(self.inner.name(), &args, cwd));
        let result = self.run_and_cut(tool_call_id, args, progress).await?;
        let is_cut = |meta: &OutputMeta| !meta.complete;
        let (Some(file), true) = (printed, result.result().output_meta().is_some_and(is_cut))
        else {
            return Ok(result);
        };
        let store = self.store.clone();
        let outline =
            tokio::task::spawn_blocking(move || source_outline::below_cut_print(&file, &store));
        let mut result = result.into_result();
        result.content.extend(outline.await.ok().flatten());
        Ok(ToolExecutionResult::plain(result))
    }
}

impl SpillingTool {
    fn filter(&self, args: &Value) -> Option<(&PinBudget, Filter)> {
        let budget = self.minimization.as_ref()?;
        Some((budget, Filter::for_args(args)))
    }

    fn minimize(
        &self,
        filter: Option<(&PinBudget, Filter)>,
        result: AgentToolResult,
    ) -> ToolExecutionResult {
        match filter.and_then(|(budget, by)| project(&by, &result, &self.store, budget)) {
            Some(projection) => ToolExecutionResult::with_projection(result, projection),
            None => ToolExecutionResult::plain(result),
        }
    }

    /// Execute the inner tool once and cut a result that is too long.
    async fn run_and_cut(
        &self,
        tool_call_id: &str,
        args: Value,
        progress: ToolProgress,
    ) -> Result<ToolExecutionResult, String> {
        // A `read artifact://<id>` is the model deliberately pulling spilled
        // content back. Re-spilling that output would be circular — it would
        // mint a fresh artifact of an artifact and stop the model ever
        // retrieving the full thing. So this one call bypasses the decorator and
        // returns the (windowed) artifact bytes verbatim. The agent loop's
        // transcript cap is the backstop against an unbounded full read.
        // `read` gives a skill in pages of the same size.
        let is_artifact_read = self.inner.name() == "read"
            && args
                .get("path")
                .and_then(|p| p.as_str())
                .map(|p| p.starts_with("artifact://") || p.starts_with("skill://"))
                .unwrap_or(false);
        // Minimizer M2 identity comes only from the already-authorized direct
        // argv or a strictly tokenized simple single-command string, derived
        // before the single inner execution without altering how bash runs.
        let filter = self.filter(&args);
        let mut result = self
            .inner
            .execute_reporting(tool_call_id, args, progress)
            .await?
            .into_result();
        if is_artifact_read {
            return Ok(ToolExecutionResult::plain(result));
        }
        // A runtime-owned producer that already bounded its result has said
        // exactly what it kept and how to recover the rest. Bounding it again
        // would nest a second notice and, when the producer's copy is itself
        // partial, mint an artifact of a preview and hand the model a
        // "full output" link to something that is not the full output.
        if result.is_bounded_by_producer() {
            return Ok(ToolExecutionResult::plain(result));
        }
        let files = StoredFiles::put(
            std::mem::take(&mut result.files),
            self.inner.name(),
            Some(&self.store),
        );
        let oversized = result
            .content
            .iter()
            .any(|c| matches!(c, Content::Text { text } if text.len() > SPILL_THRESHOLD_BYTES));
        if !oversized {
            result.content.extend(files.notice());
            return Ok(self.minimize(filter, result));
        }
        let tool = self.inner.name().to_string();
        let mut spill_meta: Option<OutputMeta> = None;
        result.content = result
            .content
            .into_iter()
            .map(|c| match c {
                Content::Text { text } if text.len() > SPILL_THRESHOLD_BYTES => {
                    let (text, meta) = self.spill_text(&tool, text);
                    // Several oversized blocks in one result: the footer is
                    // attached once below; keep the first block's metadata as
                    // the record of what was bounded.
                    spill_meta.get_or_insert(meta);
                    Content::Text { text }
                }
                other => other,
            })
            .collect();
        result.content.extend(files.notice());
        if let Some(meta) = spill_meta {
            result = result.with_output_meta(meta);
        }
        Ok(ToolExecutionResult::plain(result))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn artifact_acquisition_collects_abandoned_sessions_and_throttles_sweeps() {
        use crate::artifacts::{DurableArtifacts, DEFAULT_DURABLE_RETENTION_SECS};
        let state = tempfile::tempdir().unwrap();
        let old = std::time::SystemTime::now()
            - std::time::Duration::from_secs(DEFAULT_DURABLE_RETENTION_SECS + 60);
        let abandoned = DurableArtifacts::new(state.path(), "abandoned").unwrap();
        let expired = {
            let mut store = ArtifactStore::default().with_durable(state.path(), "abandoned");
            store.put("fixture", "abandoned body")
        };
        let expired_path = abandoned.session_dir().join(format!("{expired}.artifact"));
        std::fs::File::options()
            .write(true)
            .open(&expired_path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let mut live = ArtifactStore::default().with_durable(state.path(), "live");
        let retained = live.put("fixture", "retained body");
        drop(live);
        let provider = BuiltinProvider::with_artifact_state(state.path());
        drop(provider.artifacts_for("new-session"));
        assert!(!abandoned.session_dir().exists());
        assert_eq!(
            crate::artifacts::read_durable_artifact(state.path(), "abandoned", &expired),
            Err(crate::artifacts::DurableReadError::NotFound)
        );
        assert_eq!(
            crate::artifacts::read_durable_artifact(state.path(), "foreign", &retained),
            Err(crate::artifacts::DurableReadError::NotFound)
        );
        assert_eq!(
            crate::artifacts::read_durable_artifact(state.path(), "live", &retained)
                .unwrap()
                .1,
            b"retained body"
        );
        let retained_path = DurableArtifacts::new(state.path(), "live")
            .unwrap()
            .session_dir()
            .join(format!("{retained}.artifact"));
        std::fs::File::options()
            .write(true)
            .open(&retained_path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        drop(provider.artifacts_for("another-session"));
        assert!(retained_path.exists(), "sweeps must be throttled");
        provider.session_stores.lock().unwrap().last_artifact_sweep =
            Some(std::time::Instant::now() - std::time::Duration::from_secs(60 * 60 + 1));
        drop(provider.artifacts_for("another-session"));
        assert!(
            !retained_path.exists(),
            "sweep must run again in a long-lived provider"
        );
    }

    use super::*;
    use crate::types::AgentToolResult;
    use serde_json::{json, Value};

    fn ctx() -> SessionContext {
        SessionContext {
            cwd: PathBuf::from("/tmp"),
            session_id: Some("test-session".into()),
            hashline: false,
            artifacts: false,
            code_intelligence: true,
            structural_edits: false,
            command_output_minimization: false,
            context_window: None,
            local_only: false,
            resources: Default::default(),
            jobs: None,
        }
    }

    /// A minimal test-only tool with a configurable name and marker description.
    struct FakeTool {
        name: String,
        desc: String,
    }
    #[async_trait]
    impl AgentTool for FakeTool {
        fn name(&self) -> &str {
            &self.name
        }
        fn description(&self) -> &str {
            &self.desc
        }
        fn parameters(&self) -> Value {
            json!({ "type": "object" })
        }
        async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
            Ok(AgentToolResult::text("fake"))
        }
    }

    /// A test-only provider returning a fixed list of tools.
    struct FakeProvider {
        id: String,
        tools: Vec<SharedTool>,
    }
    #[async_trait]
    impl CapabilityProvider for FakeProvider {
        fn id(&self) -> &str {
            &self.id
        }
        async fn tools(&self, _ctx: &SessionContext) -> Vec<SharedTool> {
            self.tools.clone()
        }
    }

    fn names(tools: &[SharedTool]) -> Vec<String> {
        tools.iter().map(|t| t.name().to_string()).collect()
    }

    /// Unavailable, and never said its tools may be left out.
    struct DownProvider;
    #[async_trait]
    impl CapabilityProvider for DownProvider {
        fn id(&self) -> &str {
            "down"
        }
        async fn tools(&self, _ctx: &SessionContext) -> Vec<SharedTool> {
            vec![Arc::new(FakeTool {
                name: "down_tool".into(),
                desc: "fake".into(),
            })]
        }
        async fn health(&self) -> ProviderHealth {
            ProviderHealth::Unavailable
        }
    }

    #[tokio::test]
    async fn only_opted_in_unavailable_tools_may_be_left_out() {
        use crate::tools::browser::BrowserProvider;
        let browser = Arc::new(BrowserProvider::new(
            PathBuf::from("/unused"),
            None,
            None,
            None,
        ));
        let offered: HashSet<String> = names(&browser.tools(&ctx()).await).into_iter().collect();
        assert_eq!(offered.len(), 19);
        let registry = CapabilityRegistry::new(vec![
            Arc::new(BuiltinProvider::new()),
            browser,
            Arc::new(DownProvider),
        ]);
        let left_out = registry.unavailable_tool_names(&ctx()).await;
        if cfg!(feature = "legacy-chromium") {
            assert!(left_out.is_empty(), "a working browser keeps its tools");
        } else {
            assert_eq!(left_out, offered);
        }
        // Still registered either way.
        let all: HashSet<String> = names(&registry.tools_for_session(&ctx()).await)
            .into_iter()
            .collect();
        assert!(offered.is_subset(&all) && all.contains("down_tool"));
    }

    #[tokio::test]
    async fn builtin_provider_returns_all_default_tools() {
        let provider = BuiltinProvider::new();
        let off = SessionContext {
            code_intelligence: false,
            ..ctx()
        };
        let got_off = provider.tools(&off).await;
        assert_eq!(names(&got_off), names(&default_tools()));

        let got_on = provider.tools(&ctx()).await;
        let mut expected_on = names(&default_tools());
        expected_on.extend(names(&crate::tools::ast_edit::for_turn(
            PathBuf::from("/tmp"),
            false,
        )));
        assert_eq!(names(&got_on), expected_on);
    }

    #[tokio::test]
    async fn builtin_provider_keeps_todo_per_session_and_isolates_sessions() {
        let provider = BuiltinProvider::new();
        let first = provider.tools(&ctx()).await;
        let todo = first
            .iter()
            .find(|tool| tool.name() == "todo")
            .expect("todo present");
        todo.execute("add", json!({"action": "add", "text": "pinned"}))
            .await
            .expect("add succeeds");

        let same_session = provider.tools(&ctx()).await;
        let listed = same_session
            .iter()
            .find(|tool| tool.name() == "todo")
            .expect("todo present")
            .execute("list", json!({"action": "list"}))
            .await
            .expect("list succeeds");
        assert!(matches!(
            listed.content.as_slice(),
            [ocean_protocol::Content::Text { text }] if text.contains("pinned")
        ));

        let mut other = ctx();
        other.session_id = Some("other-session".into());
        let isolated = provider.tools(&other).await;
        let listed = isolated
            .iter()
            .find(|tool| tool.name() == "todo")
            .expect("todo present")
            .execute("list", json!({"action": "list"}))
            .await
            .expect("list succeeds");
        assert!(matches!(
            listed.content.as_slice(),
            [ocean_protocol::Content::Text { text }] if text == "(empty)"
        ));
    }

    #[tokio::test]
    async fn session_todos_evicts_oldest_empty_and_keeps_recently_touched() {
        let provider = BuiltinProvider::new();
        // Fill to cap with empty sessions.
        for i in 0..MAX_SESSION_TODOS {
            let mut ctx = ctx();
            ctx.session_id = Some(format!("ev-{i}"));
            provider.tools(&ctx).await;
        }
        // Re-touch ev-0 so it is no longer the oldest.
        let mut ctx = ctx();
        ctx.session_id = Some("ev-0".into());
        provider.tools(&ctx).await;
        // One more distinct session forces an eviction of the oldest empty.
        ctx.session_id = Some("ev-overflow".into());
        provider.tools(&ctx).await;

        let guard = provider.todos.lock().expect("lock");
        assert!(
            guard.tools.contains_key("ev-0"),
            "recently-touched ev-0 must survive"
        );
        assert!(
            !guard.tools.contains_key("ev-1"),
            "oldest untouched empty ev-1 must be evicted"
        );
        assert!(
            guard.tools.contains_key("ev-overflow"),
            "new session must be present"
        );
        assert!(
            guard.tools.len() <= MAX_SESSION_TODOS,
            "map len {} reclaimed toward bound",
            guard.tools.len(),
        );
    }

    #[tokio::test]
    async fn session_todos_survives_non_empty_oldest_under_pressure() {
        let provider = BuiltinProvider::new();
        // Insert a non-empty session first so it is the oldest touch.
        let mut non_empty_ctx = ctx();
        non_empty_ctx.session_id = Some("keeper".into());
        let tools = provider.tools(&non_empty_ctx).await;
        let keeper = tools
            .iter()
            .find(|t| t.name() == "todo")
            .expect("todo present")
            .clone();
        keeper
            .execute("add", json!({"action": "add", "text": "pinned"}))
            .await
            .expect("add succeeds");
        drop(keeper);
        drop(tools);

        // Fill the rest of the map with empty sessions up to the soft bound.
        for i in 0..(MAX_SESSION_TODOS - 1) {
            let mut ctx = ctx();
            ctx.session_id = Some(format!("fill-{i}"));
            provider.tools(&ctx).await;
        }

        // Now at the bound. "keeper" is non-empty; all others are empty.
        // One more distinct session: the oldest empty must be evicted, not keeper.
        let mut ctx = ctx();
        ctx.session_id = Some("overflow".into());
        provider.tools(&ctx).await;

        let guard = provider.todos.lock().expect("lock");
        assert!(
            guard.tools.contains_key("keeper"),
            "non-empty oldest must survive despite pressure"
        );
        assert!(
            guard.tools.contains_key("overflow"),
            "new session must be present"
        );
        assert!(
            guard.tools.len() <= MAX_SESSION_TODOS,
            "map len {} reclaimed toward bound",
            guard.tools.len(),
        );
    }

    #[tokio::test]
    async fn session_todos_shrinks_back_after_overgrowth_when_entries_cleared() {
        let provider = BuiltinProvider::new();
        // Create overgrowth: fill the map with 1_034 non-empty sessions
        // (cap + 10). All are non-empty so nothing can be evicted; the map
        // grows past MAX_SESSION_TODOS.
        for i in 0..(MAX_SESSION_TODOS + 10) {
            let mut ctx = ctx();
            ctx.session_id = Some(format!("keep-{i}"));
            let tools = provider.tools(&ctx).await;
            let todo = tools
                .iter()
                .find(|t| t.name() == "todo")
                .expect("todo present");
            todo.execute("add", json!({"action": "add", "text": format!("item-{i}")}))
                .await
                .expect("add succeeds");
        }
        // Verify overgrowth: map exceeds the soft bound.
        {
            let guard = provider.todos.lock().expect("lock");
            assert!(
                guard.tools.len() > MAX_SESSION_TODOS,
                "overgrowth must exceed soft bound, got {}",
                guard.tools.len(),
            );
        }

        // Now clear the first 50 entries to create empty reclaimable slots,
        // leaving non-empty keep-50..keep-1033 intact.
        for i in 0..50 {
            let mut ctx = ctx();
            ctx.session_id = Some(format!("keep-{i}"));
            let tools = provider.tools(&ctx).await;
            let todo = tools
                .iter()
                .find(|t| t.name() == "todo")
                .expect("todo present");
            todo.execute("clear", json!({"action": "clear"}))
                .await
                .expect("clear succeeds");
        }
        // Insert one new session to trigger the eviction loop.
        let mut ctx = ctx();
        ctx.session_id = Some("fresh".into());
        provider.tools(&ctx).await;

        let guard = provider.todos.lock().expect("lock");
        // After the loop drain, the map must have shrunk to <= MAX_SESSION_TODOS.
        assert!(
            guard.tools.len() <= MAX_SESSION_TODOS,
            "after clearing 50 and inserting fresh, map len {} must shrink to ≤ {MAX_SESSION_TODOS}",
            guard.tools.len(),
        );
        // fresh must be present.
        assert!(guard.tools.contains_key("fresh"));
        // A non-empty survivor from the uncleared range must still be present.
        assert!(
            guard.tools.contains_key("keep-100"),
            "non-empty keep-100 must survive the shrink"
        );
        // At least some cleared entries must be gone (we cleared 50; the loop
        // should drain the overflow + leave room for fresh).
        let still_present_cleared = (0..50)
            .filter(|i| guard.tools.contains_key(&format!("keep-{i}")))
            .count();
        assert!(
            still_present_cleared < 50,
            "some cleared entries must be evicted; {still_present_cleared} still present"
        );
    }

    #[tokio::test]
    async fn session_todos_evicts_cleared_entry() {
        let provider = BuiltinProvider::new();
        // Create a non-empty session, then clear it so it becomes empty.
        let mut clear_ctx = ctx();
        clear_ctx.session_id = Some("clear-me".into());
        let tools = provider.tools(&clear_ctx).await;
        let todo = tools
            .iter()
            .find(|t| t.name() == "todo")
            .expect("todo present")
            .clone();
        todo.execute("add", json!({"action": "add", "text": "transient"}))
            .await
            .expect("add succeeds");
        // Clear → becomes empty, making it evictable.
        todo.execute("clear", json!({"action": "clear"}))
            .await
            .expect("clear succeeds");
        // Verify the tool reports empty state.
        let listed = todo
            .execute("list", json!({"action": "list"}))
            .await
            .expect("list succeeds");
        assert!(matches!(
            listed.content.as_slice(),
            [ocean_protocol::Content::Text { text }] if text == "(empty)"
        ));
        drop(todo);
        drop(tools);

        // Fill up to the soft bound with other empty sessions.
        for i in 1..MAX_SESSION_TODOS {
            let mut ctx = ctx();
            ctx.session_id = Some(format!("fill-{i}"));
            provider.tools(&ctx).await;
        }

        // One more forces eviction of the oldest empty — "clear-me".
        let mut ctx = ctx();
        ctx.session_id = Some("overflow".into());
        provider.tools(&ctx).await;

        let guard = provider.todos.lock().expect("lock");
        assert!(
            !guard.tools.contains_key("clear-me"),
            "cleared entry must be evicted as oldest empty"
        );
        assert!(
            guard.tools.contains_key("overflow"),
            "new session must be present"
        );
    }

    #[tokio::test]
    async fn hashline_profile_offers_both_surgical_editors() {
        let provider = BuiltinProvider::new();
        let mut context = ctx();
        context.hashline = true;

        let got = names(&provider.tools(&context).await);

        assert!(got.contains(&"hashline_edit".to_string()));
        assert!(got.contains(&"edit".to_string()));
        assert!(got.contains(&"write".to_string()));
    }

    #[tokio::test]
    async fn plain_profile_keeps_legacy_editor() {
        let provider = BuiltinProvider::new();
        let got = names(&provider.tools(&ctx()).await);

        assert!(got.contains(&"edit".to_string()));
        assert!(!got.contains(&"hashline_edit".to_string()));
        assert!(got.contains(&"write".to_string()));
    }

    #[tokio::test]
    async fn registry_builtin_only_matches_default_tools() {
        let registry = CapabilityRegistry::builtin_only();
        let off = SessionContext {
            code_intelligence: false,
            ..ctx()
        };
        let got = registry.tools_for_session(&off).await;
        let expected = default_tools();
        // Behaviour preservation: the exact vec (names + order) that used to
        // reach run_agent still does.
        assert_eq!(names(&got), names(&expected));
    }

    /// The tool definitions open every prompt: one other byte in them, and no
    /// provider finds the prompt in its cache.
    #[tokio::test]
    async fn native_search_changes_the_definition_of_grep_alone() {
        let dir = tempfile::tempdir().unwrap();
        let bound = SessionContext {
            cwd: dir.path().into(),
            ..ctx()
        };
        let unbound = SessionContext {
            session_id: None,
            ..bound.clone()
        };
        for ctx in [bound, unbound] {
            let mut definitions = Vec::new();
            for (provider, engine) in [
                (BuiltinProvider::new(), "classic"),
                (
                    BuiltinProvider::new().with_search_engine(SearchEngine::Native),
                    "native",
                ),
            ] {
                let tools = CapabilityRegistry::new(vec![Arc::new(provider)])
                    .tools_for_session(&ctx)
                    .await;
                let grep = tools.iter().find(|tool| tool.name() == "grep").unwrap();
                let args = json!({"pattern": "x", "path": dir.path()});
                let result = grep.execute("test", args).await.unwrap();
                assert_eq!(result.details["search"]["engine"], engine);
                definitions.push(
                    tools
                        .iter()
                        .map(|tool| {
                            let definition = crate::types::tool_def(tool.as_ref());
                            let bytes = serde_json::to_string(&definition).unwrap();
                            (definition.name, bytes)
                        })
                        .collect::<Vec<_>>(),
                );
            }
            assert_eq!(definitions[0].len(), definitions[1].len());
            let changed: Vec<_> = std::iter::zip(&definitions[0], &definitions[1])
                .filter(|(classic, native)| classic != native)
                .map(|(classic, native)| (classic.0.as_str(), native.0.as_str()))
                .collect();
            assert_eq!(changed, [("grep", "grep")]);
        }
    }

    #[tokio::test]
    async fn registry_merges_second_provider() {
        let fake = Arc::new(FakeProvider {
            id: "fake".into(),
            tools: vec![Arc::new(FakeTool {
                name: "fake_tool".into(),
                desc: "a fake".into(),
            })],
        });
        let registry = CapabilityRegistry::new(vec![Arc::new(BuiltinProvider::new()), fake]);
        let got = names(&registry.tools_for_session(&ctx()).await);
        assert!(got.contains(&"fake_tool".to_string()));
        assert_eq!(got.last().unwrap(), "fake_tool", "extra tool appended last");
        for n in names(&default_tools()) {
            assert!(got.contains(&n), "missing built-in {n}");
        }
    }

    /// OCEAN-60: the built-in provider rebinds `component_wait` to the turn's
    /// session id from SessionContext. The rebound tool runs without a
    /// model-supplied `session_id` arg (it times out rather than erroring on a
    /// missing arg). With no session in the ctx, the unbound default falls back
    /// to requiring the arg.
    #[tokio::test]
    async fn builtin_provider_injects_session_into_component_wait() {
        let provider = BuiltinProvider::new();

        // With a session bound in ctx, component_wait needs no session arg.
        let got = provider.tools(&ctx()).await;
        let wait = got
            .iter()
            .find(|t| t.name() == "component_wait")
            .expect("component_wait present");
        let err = wait
            .execute("c1", json!({ "id": "x", "timeout_ms": 1 }))
            .await
            .expect_err("a 1ms wait with no interaction times out");
        assert!(err.contains("timed out"), "expected timeout, got: {err}");

        // With no session in ctx, the unbound default still requires the arg.
        let no_sess = SessionContext {
            cwd: PathBuf::from("/tmp"),
            session_id: None,
            hashline: false,
            artifacts: false,
            code_intelligence: true,
            structural_edits: false,
            command_output_minimization: false,
            context_window: None,
            local_only: false,
            resources: Default::default(),
            jobs: None,
        };
        let got = provider.tools(&no_sess).await;
        let wait = got
            .iter()
            .find(|t| t.name() == "component_wait")
            .expect("component_wait present");
        let err = wait
            .execute("c2", json!({ "id": "x", "timeout_ms": 1 }))
            .await
            .expect_err("missing session arg with no binding errors");
        assert!(
            err.contains("session_id"),
            "expected session_id error, got: {err}"
        );
    }

    /// OCEAN-271: the built-in provider rebinds `slack_canvas` to the turn's
    /// session id too, so a `read` resolves bridge-fulfilled content the daemon
    /// stored under that session. With a session in ctx, a read of a
    /// pre-fulfilled canvas returns `fetched`; with no session, the unbound
    /// default stays `pending_bridge`.
    #[tokio::test]
    async fn builtin_provider_injects_session_into_slack_canvas() {
        use crate::tools::slack_canvas::{
            canvas_fulfillment_key_for_op, CANVAS_FULFILLMENT_REGISTRY,
        };
        use ocean_agent_sdk::slack_canvas::{SlackCanvasId, SlackCanvasOp, SlackCanvasResult};

        let provider = BuiltinProvider::new();
        let canvas = "F_CAP_271";

        // Seed a fulfillment under the ctx() session, as the daemon would.
        CANVAS_FULFILLMENT_REGISTRY.put(
            "test-session",
            canvas_fulfillment_key_for_op(&SlackCanvasOp::Read {
                canvas_id: SlackCanvasId::new(canvas),
            }),
            SlackCanvasResult::fulfilled_read(SlackCanvasId::new(canvas), "live body", json!(null)),
        );

        // Session bound → read surfaces fetched content.
        let got = provider.tools(&ctx()).await;
        let tool = got
            .iter()
            .find(|t| t.name() == "slack_canvas")
            .expect("slack_canvas present");
        let res = tool
            .execute("cap-271", json!({ "op": "read", "canvas_id": canvas }))
            .await
            .expect("read executes");
        assert_eq!(res.details["fetch_status"], "fetched");
        assert_eq!(res.details["contents"], "live body");

        // No session in ctx → unbound default can't scope the lookup → pending.
        let no_sess = SessionContext {
            cwd: PathBuf::from("/tmp"),
            session_id: None,
            hashline: false,
            artifacts: false,
            code_intelligence: true,
            structural_edits: false,
            command_output_minimization: false,
            context_window: None,
            local_only: false,
            resources: Default::default(),
            jobs: None,
        };
        let got = provider.tools(&no_sess).await;
        let tool = got
            .iter()
            .find(|t| t.name() == "slack_canvas")
            .expect("slack_canvas present");
        let res = tool
            .execute("cap-271-b", json!({ "op": "read", "canvas_id": canvas }))
            .await
            .expect("read executes");
        assert_eq!(res.details["fetch_status"], "pending_bridge");
    }

    #[tokio::test]
    async fn registry_dedup_first_wins_builtins_cannot_be_shadowed() {
        // A provider that tries to shadow `bash`.
        let shadow = Arc::new(FakeProvider {
            id: "shadow".into(),
            tools: vec![Arc::new(FakeTool {
                name: "bash".into(),
                desc: "SHADOW".into(),
            })],
        });
        let registry = CapabilityRegistry::new(vec![Arc::new(BuiltinProvider::new()), shadow]);
        let got = registry.tools_for_session(&ctx()).await;
        let bashes: Vec<_> = got.iter().filter(|t| t.name() == "bash").collect();
        assert_eq!(bashes.len(), 1, "exactly one bash survives dedup");
        assert_ne!(
            bashes[0].description(),
            "SHADOW",
            "built-in bash wins over the shadow"
        );
    }

    #[tokio::test]
    async fn registry_preserves_order_across_providers() {
        let a = Arc::new(FakeProvider {
            id: "a".into(),
            tools: vec![Arc::new(FakeTool {
                name: "a_tool".into(),
                desc: "".into(),
            })],
        });
        let b = Arc::new(FakeProvider {
            id: "b".into(),
            tools: vec![Arc::new(FakeTool {
                name: "b_tool".into(),
                desc: "".into(),
            })],
        });
        let registry = CapabilityRegistry::new(vec![Arc::new(BuiltinProvider::new()), a, b]);
        let got = names(&registry.tools_for_session(&ctx()).await);
        let i_a = got.iter().position(|n| n == "a_tool").unwrap();
        let i_b = got.iter().position(|n| n == "b_tool").unwrap();
        let n_builtin = names(&default_tools()).len();
        assert!(i_a < i_b, "provider order preserved");
        assert!(i_a >= n_builtin, "built-ins come first");
    }

    #[tokio::test]
    async fn tools_for_session_has_unique_names() {
        // The invariant run_agent's dispatch map relies on.
        let dup = Arc::new(FakeProvider {
            id: "dup".into(),
            tools: vec![
                Arc::new(FakeTool {
                    name: "read".into(),
                    desc: "".into(),
                }),
                Arc::new(FakeTool {
                    name: "x".into(),
                    desc: "".into(),
                }),
                Arc::new(FakeTool {
                    name: "x".into(),
                    desc: "".into(),
                }),
            ],
        });
        let registry = CapabilityRegistry::new(vec![Arc::new(BuiltinProvider::new()), dup]);
        let got = names(&registry.tools_for_session(&ctx()).await);
        let mut sorted = got.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            got.len(),
            "no duplicate tool names reach the loop"
        );
    }
}

#[cfg(test)]
mod session_store_tests {
    use super::*;

    fn cache(max_sessions: usize, max_bytes: usize) -> SessionStores {
        SessionStores {
            max_sessions,
            max_bytes,
            ..SessionStores::default()
        }
    }

    #[test]
    fn session_stores_count_cap_and_hits_refresh_lru() {
        let mut cache = cache(2, usize::MAX);
        drop(cache.get_or_insert("a"));
        drop(cache.get_or_insert("b"));
        drop(cache.get_or_insert("a"));
        drop(cache.get_or_insert("c"));
        assert_eq!(cache.entries.len(), 2);
        assert!(cache.entries.contains_key("a"));
        assert!(!cache.entries.contains_key("b"));
        assert_eq!(
            cache.recency.iter().map(String::as_str).collect::<Vec<_>>(),
            ["a", "c"]
        );
    }

    #[test]
    fn session_stores_byte_cap_observes_growth_on_cache_hits() {
        let mut cache = cache(10, 8);
        let a = cache.get_or_insert("a");
        a.artifacts.lock().unwrap().put("text", "€x");
        drop(a);
        let b = cache.get_or_insert("b");
        b.artifacts
            .lock()
            .unwrap()
            .put_bytes("binary", vec![0, 255, 226, 130, 172]);
        drop(b);
        // A hit, not only a new session, must run byte-pressure maintenance.
        let b = cache.get_or_insert("b");
        assert_eq!(cache.entries.len(), 1);
        assert!(!cache.entries.contains_key("a"));
        assert_eq!(b.artifacts.lock().unwrap().total_bytes(), 5);
    }

    #[test]
    fn session_stores_eviction_drops_all_three_stores_and_recreates_fresh_state() {
        let mut cache = cache(1, usize::MAX);
        let a = cache.get_or_insert("a");
        a.snapshots.lock().unwrap().record("a.rs", "text", []);
        let old_id = a.artifacts.lock().unwrap().put("tool", "artifact");
        a.noop_guard
            .lock()
            .unwrap()
            .observe_noop("a.rs", "patch")
            .unwrap();
        let snapshots = Arc::downgrade(&a.snapshots);
        let artifacts = Arc::downgrade(&a.artifacts);
        let guard = Arc::downgrade(&a.noop_guard);
        drop(a);
        drop(cache.get_or_insert("b"));
        assert!(snapshots.upgrade().is_none());
        assert!(artifacts.upgrade().is_none());
        assert!(guard.upgrade().is_none());
        let a = cache.get_or_insert("a");
        assert_eq!(a.snapshots.lock().unwrap().tracked_paths(), 0);
        assert!(a.artifacts.lock().unwrap().is_empty());
        let new_id = a.artifacts.lock().unwrap().put("tool", "new artifact");
        assert_ne!(old_id, new_id);
        assert!(a.artifacts.lock().unwrap().get(&old_id).is_none());
        assert!(a
            .noop_guard
            .lock()
            .unwrap()
            .observe_noop("a.rs", "patch")
            .is_ok());
    }

    #[test]
    fn session_stores_any_active_handle_pins_whole_bundle() {
        // Each individual store type must pin its siblings, including across
        // overflow and repeated acquisitions for the same session.
        for kind in 0..3 {
            let mut cache = cache(1, 0);
            let a = cache.get_or_insert("a");
            a.snapshots.lock().unwrap().record("a.rs", "text", []);
            let snapshots = Arc::downgrade(&a.snapshots);
            let artifacts = Arc::downgrade(&a.artifacts);
            let guard = Arc::downgrade(&a.noop_guard);
            let pin: Box<dyn std::any::Any> = match kind {
                0 => Box::new(a.snapshots.clone()),
                1 => Box::new(a.artifacts.clone()),
                _ => Box::new(a.noop_guard.clone()),
            };
            drop(a);
            drop(cache.get_or_insert("b"));
            let again = cache.get_or_insert("a");
            assert!(Arc::ptr_eq(&again.snapshots, &snapshots.upgrade().unwrap()));
            assert!(Arc::ptr_eq(&again.artifacts, &artifacts.upgrade().unwrap()));
            assert!(Arc::ptr_eq(&again.noop_guard, &guard.upgrade().unwrap()));
            drop(again);
            drop(pin);
            drop(cache.get_or_insert("c"));
            assert_eq!(cache.entries.len(), 1);
            assert!(snapshots.upgrade().is_none());
            assert!(artifacts.upgrade().is_none());
            assert!(guard.upgrade().is_none());
        }
    }

    #[test]
    fn session_stores_byte_cap_includes_noop_guard_paths() {
        let mut cache = cache(10, 1);
        let a = cache.get_or_insert("a");
        a.noop_guard
            .lock()
            .unwrap()
            .observe_noop("path", "patch")
            .unwrap();
        drop(a);
        drop(cache.get_or_insert("b"));
        assert!(!cache.entries.contains_key("a"));
    }

    #[test]
    fn session_stores_active_lock_does_not_block_acquisition() {
        let mut cache = cache(1, 8);
        let a = cache.get_or_insert("a");
        let _lock = a.snapshots.lock().unwrap();
        let b = cache.get_or_insert("b");
        assert!(cache.entries.contains_key("a"));
        assert!(cache.entries.contains_key("b"));
        drop(b);
    }
}
