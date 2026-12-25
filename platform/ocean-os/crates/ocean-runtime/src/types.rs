use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use ocean_protocol::{
    AssistantMessage, Content, Message, Model, Provider, StreamOptions, ThinkingLevel, Tool,
};
use serde_json::Value;

use crate::artifacts::SharedArtifacts;
use crate::progress::ToolProgress;
use crate::round_listener::RoundListener;
use crate::tool_files::ToolFile;

/// Process-wide monotonic id for committed file mutations. Every
/// [`ToolSideEffect::FileMutation`] carries the value it minted, so a consumer
/// can tell whether a result it computed for a path still describes the newest
/// write to that path.
static NEXT_MUTATION_ID: AtomicU64 = AtomicU64::new(1);

/// Mint the next mutation id. Public so a test can build a fence explicitly.
pub fn next_mutation_id() -> u64 {
    NEXT_MUTATION_ID.fetch_add(1, Ordering::Relaxed)
}

/// The committed-write side effect of a built-in code tool (IDE01).
///
/// Tools call this only after `fs::write` succeeded; the returned effect goes
/// into [`AgentToolResult::side_effects`] and the agent loop hands it to the
/// turn's [`MutationSink`], if one was attached.
pub fn file_mutated(path: &Path) -> ToolSideEffect {
    ToolSideEffect::FileMutation {
        path: path.to_path_buf(),
        mutation_id: next_mutation_id(),
    }
}

/// A per-turn consumer of committed code-tool mutations.
///
/// The agent loop calls `record` for every [`ToolSideEffect::FileMutation`] a
/// tool produced, in tool completion order, and `drain` once after the batch's
/// results are in the transcript — the "next yield" point where deferred work
/// may run. Nothing in the runtime inspects the paths; the consumer (deferred
/// LSP diagnostics) owns that. `drain` runs on the loop's critical path, so an
/// implementation must bound its own waits; the loop races it against
/// cancellation and checkpoints the finished batch before it starts.
///
/// One exception to "only the loop forwards": a tool whose failure path can
/// only return a plain error string (`hashline_edit`, when a later write of a
/// multi-file patch fails) records the writes it already committed itself
/// before returning the error, so they are never dropped with the error.
#[async_trait]
pub trait MutationSink: Send + Sync {
    /// One committed write. Called once per successful `write`/`edit`/
    /// `hashline_edit` target.
    fn record(&self, mutation: &ToolSideEffect);
    /// The batch is complete; return any deferred note for the model. The text
    /// becomes a user-role message placed after the batch's tool results, so it
    /// is delivered to the provider on the next round. `None` adds nothing.
    async fn drain(&self) -> Option<String>;
}

/// An [`Arc<dyn MutationSink>`] shared between a turn's config and its tools.
pub type SharedMutationSink = Arc<dyn MutationSink>;

/// Build the side effect for a committed write when a sink is bound, so the
/// path and its fence id always come from one place. `None` without a sink:
/// an unbound run must not mint ids or carry effects it will never consume.
pub fn mutation_effect(sink: Option<&SharedMutationSink>, path: &Path) -> Option<ToolSideEffect> {
    sink.map(|_| file_mutated(path))
}

/// Pass each committed mutation in `effects` to `sink`. No-op without a sink.
pub fn forward_mutations(sink: Option<&SharedMutationSink>, effects: &[ToolSideEffect]) {
    let Some(sink) = sink else {
        return;
    };
    for effect in effects {
        if let mutation @ ToolSideEffect::FileMutation { .. } = effect {
            sink.record(mutation);
        }
    }
}

/// A no-op sink for runs that have no deferred diagnostics consumer.
pub struct NoopMutationSink;

#[async_trait]
impl MutationSink for NoopMutationSink {
    fn record(&self, _mutation: &ToolSideEffect) {}
    async fn drain(&self) -> Option<String> {
        None
    }
}

/// Side-effect events a tool may emit during execution. The agent loop forwards
/// these onto the event bus after the tool returns. This avoids threading a
/// mutable event sender through every tool's `execute` signature.
#[derive(Debug, Clone)]
pub enum ToolSideEffect {
    Render {
        id: String,
        kind: String,
        props: Value,
        replace: bool,
    },
    Unmount {
        id: String,
    },
    /// Signals the daemon that a browser tool started (`active: true`) or the
    /// turn's browser work is winding down (`active: false`). The daemon relays
    /// this onto the SSE bus as `browser-active` / `browser-idle` so the
    /// extension side panel can auto-focus / release.
    BrowserActivity {
        active: bool,
    },
    /// One or more validated `surface_patch` operations the agent emitted for a
    /// canvas. The agent loop forwards this onto the event bus; Slice 3 wires the
    /// daemon to wrap each patch in a [`SurfacePatchEnvelope`] (stamping
    /// session/surface/actor/timestamp) and stream it over `/v1/agent/events`.
    /// The client ledger owns the authoritative revision; the runtime only
    /// reports the patches it accepted.
    ///
    /// [`SurfacePatchEnvelope`]: ocean_agent_sdk::surface::SurfacePatchEnvelope
    SurfacePatch {
        canvas_id: String,
        patches: Vec<ocean_agent_sdk::surface::SurfacePatch>,
    },
    /// A built-in code tool committed a file write (IDE01). Emitted only after
    /// the bytes reached the filesystem — a failed, refused or permission-denied
    /// edit never produces one. The loop hands each to the run's
    /// [`MutationSink`](crate::types::MutationSink) when the turn attached one;
    /// it is never placed on the live event bus. `mutation_id` is unique for
    /// the process, so a consumer can fence stale work by comparing it with
    /// the latest id it has seen for the path.
    FileMutation {
        path: PathBuf,
        mutation_id: u64,
    },
    /// A validated `slack_canvas` operation the agent emitted (OCEAN-214 ph2).
    /// The agent loop forwards this onto the event bus; the Slack canvas bridge
    /// (`ocean-agents`, a later phase) round-trips the op to the real Slack Canvas
    /// API (`canvases.create`/`canvases.edit`/`canvases.read`) and, for `read`,
    /// populates the agent-facing contents. The runtime only emits the validated,
    /// contracted op here — it does not itself call Slack.
    SlackCanvas {
        op: ocean_agent_sdk::slack_canvas::SlackCanvasOp,
    },
}

/// A live result returned from a tool execution.
#[derive(Debug, Clone, Default)]
pub struct AgentToolResult {
    pub content: Vec<Content>,
    pub details: Value,
    pub terminate: bool,
    /// Optional side-effect events the tool wants emitted after its result.
    /// The agent loop emits these onto the event bus during
    /// `ToolExecutionEnd` handling.
    pub side_effects: Vec<ToolSideEffect>,
    /// Files the tool returned beside its content. The registry's spill wrapper
    /// keeps them as session artifacts and names each address in the content.
    pub files: Vec<ToolFile>,
    /// Runtime-owned bounded-output metadata (TH02). `None` for an untouched
    /// result. The loop folds it into the live `ToolExecutionEnd.details` under
    /// `meta` and appends its footer to the transcript copy; it is never part
    /// of the provider-visible content the tool itself authored.
    pub output: Option<crate::output_meta::OutputMeta>,
    /// Sealed: a runtime-owned producer already bounded this result, so the
    /// legacy spill wrapper must not bound it a second time and issue a
    /// misleading full-output link for a preview that is already partial.
    /// Not public and not settable through any public constructor — an
    /// external [`AgentTool`] returns ordinary results and is bounded by the
    /// wrapper exactly as before. Public only so other crates' struct literals
    /// may use `..Default::default()`; there is no public way to set it.
    pub bounded_by_producer: bool,
    /// Set when the call is over and its command is not.
    pub goes_on: Option<GoesOn>,
}

/// A command that goes on after its call.
#[derive(Debug, Clone)]
pub struct GoesOn {
    /// Fires when nothing of the command is left.
    pub ended: tokio_util::sync::CancellationToken,
    /// The model did not ask for it, so what it asked for in the same step may
    /// need the command to be done. The loop does not start that.
    pub cut_off: bool,
}

impl AgentToolResult {
    pub fn text(s: impl Into<String>) -> Self {
        Self {
            content: vec![Content::text(s)],
            ..Default::default()
        }
    }

    /// Crate-private: record that a runtime-owned producer already bounded
    /// this result (see the field docs).
    pub(crate) fn bounded(mut self) -> Self {
        self.bounded_by_producer = true;
        self
    }

    /// Whether a runtime-owned producer already bounded this result.
    pub(crate) fn is_bounded_by_producer(&self) -> bool {
        self.bounded_by_producer
    }
}

/// A request-only replacement for one tool result, visible to the provider
/// only during the active run (minimizer M2).
///
/// Crate-private: only the runtime's output-economy wrapper can construct one,
/// so external [`AgentTool`] implementations cannot forge a projection. The
/// lease keeps the exact raw recovery artifact reachable while the projection's
/// `read artifact://<id>` footer can be sent.
pub(crate) struct ProviderProjection {
    pub(crate) content: Vec<Content>,
    pub(crate) lease: crate::artifacts::ArtifactLease,
}

/// The outcome of one tool execution as the agent loop consumes it.
///
/// Opaque by design: it always carries the ordinary [`AgentToolResult`] (the
/// authority for live events, checkpoints, and saved history) and may carry a
/// sealed provider-only projection that the runtime alone can create. It is
/// never serialized or emitted.
pub struct ToolExecutionResult {
    result: AgentToolResult,
    projection: Option<ProviderProjection>,
}

impl ToolExecutionResult {
    /// The ordinary result with no provider projection.
    pub fn plain(result: AgentToolResult) -> Self {
        Self {
            result,
            projection: None,
        }
    }

    pub(crate) fn with_projection(result: AgentToolResult, projection: ProviderProjection) -> Self {
        Self {
            result,
            projection: Some(projection),
        }
    }

    /// The ordinary (raw) tool result.
    pub fn result(&self) -> &AgentToolResult {
        &self.result
    }

    /// Discard any provider projection (releasing its artifact lease) and
    /// return the ordinary result.
    pub fn into_result(self) -> AgentToolResult {
        self.result
    }

    /// Whether a sealed provider-only projection is attached.
    pub fn has_provider_projection(&self) -> bool {
        self.projection.is_some()
    }

    /// The provider-only replacement content, when a projection is attached.
    pub fn provider_content(&self) -> Option<&[Content]> {
        self.projection.as_ref().map(|p| p.content.as_slice())
    }

    /// The pinned recovery artifact id, when a projection is attached.
    pub fn recovery_artifact_id(&self) -> Option<&str> {
        self.projection.as_ref().map(|p| p.lease.id())
    }

    pub(crate) fn into_parts(self) -> (AgentToolResult, Option<ProviderProjection>) {
        (self.result, self.projection)
    }
}

impl std::fmt::Debug for ToolExecutionResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print content: results can carry file bodies or secrets.
        f.debug_struct("ToolExecutionResult")
            .field("has_provider_projection", &self.projection.is_some())
            .finish_non_exhaustive()
    }
}

/// How a tool may be scheduled relative to the other tool calls in the same
/// assistant batch.
///
/// The agent loop executes a batch of tool calls by walking it in order and
/// running maximal runs of consecutive [`Shared`](Concurrency::Shared) tools
/// *concurrently*, while an [`Exclusive`](Concurrency::Exclusive) tool acts as a
/// barrier: everything before it finishes first, it runs alone, and everything
/// after it waits. This mirrors oh-my-pi's `executeToolCalls` scheduler — the
/// read-heavy common case (several `read`/`grep`/`glob` in one batch) fans out,
/// while a mutating tool (`write`/`edit`/`bash`) never races a neighbour it
/// could observe or corrupt.
///
/// The default is [`Exclusive`](Concurrency::Exclusive) — the *safe* default:
/// a tool parallelizes only when it explicitly opts in by returning `Shared`,
/// so a new side-effecting tool is never accidentally run concurrently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Concurrency {
    /// Free of side effects a sibling could observe; safe to run concurrently
    /// with other `Shared` tools. Pure reads: `read`, `ls`, `grep`, `glob`,
    /// `web_fetch`.
    Shared,
    /// Mutates state or has side effects; must run alone — a full barrier
    /// against every other tool in the batch. The default.
    Exclusive,
}

/// Permission outcome for a tool call. Returned by a [`PermissionPolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow,
    /// Allow this call and remember the choice for the rest of the run.
    AllowSession,
    /// Deny this call; emit an error tool result with `reason`.
    Deny {
        reason: String,
    },
}

/// User-supplied permission policy. Implementations may prompt interactively or
/// consult a static allow-list.
#[async_trait]
pub trait PermissionPolicy: Send + Sync {
    /// Decide whether this call should enter the approval path. The runtime
    /// supplies the tool's conservative `requires_permission` classification;
    /// interactive policies may broaden it (manual/always-ask) or narrow it
    /// only under an explicit operator bypass. Keeping this on the policy makes
    /// approval mode daemon-owned instead of a client-side event race.
    fn should_check(
        &self,
        _tool_name: &str,
        _args: &Value,
        tool_requires_permission: bool,
    ) -> bool {
        tool_requires_permission
    }

    async fn check(&self, tool_name: &str, args: &Value) -> PermissionDecision;

    /// Ask the operator for this exact action. Static or bypass policies must
    /// fail closed unless they implement a real explicit decision path.
    async fn check_explicit(&self, _tool_name: &str, _preview: &Value) -> PermissionDecision {
        PermissionDecision::Deny {
            reason: "this action requires explicit operator approval".into(),
        }
    }
}

/// Always-allow policy — useful for tests and non-interactive runs.
pub struct AllowAllPolicy;

#[async_trait]
impl PermissionPolicy for AllowAllPolicy {
    async fn check(&self, _tool_name: &str, _args: &Value) -> PermissionDecision {
        PermissionDecision::Allow
    }
}

/// The limit on one tool call when nothing sets another:
/// `OCEAN_TOOL_TIMEOUT_SECS`, or 600 seconds.
pub fn default_tool_timeout() -> std::time::Duration {
    let raw = std::env::var("OCEAN_TOOL_TIMEOUT_SECS").ok();
    std::time::Duration::from_secs(
        raw.as_deref()
            .and_then(|value| value.trim().parse().ok())
            .filter(|seconds| *seconds > 0)
            .unwrap_or(600),
    )
}

/// Tool execution trait — analog of `AgentTool.execute` in TS.
///
/// `Any` lets the runtime recognize its own built-in tools (the minimizer M2
/// output-economy wrapper only ever minimizes the built-in `BashTool`); every
/// `'static` implementor satisfies it automatically.
#[async_trait]
pub trait AgentTool: Send + Sync + Any {
    fn name(&self) -> &str;
    fn label(&self) -> &str {
        self.name()
    }
    fn description(&self) -> &str;
    fn parameters(&self) -> Value;
    /// Whether the tool requires user permission by default. Read-only tools
    /// (`read`, `ls`, `grep`, `glob`) return `false`; mutating or side-effecting
    /// tools (`bash`, `write`, `edit`) return `true`.
    fn requires_permission(&self) -> bool {
        false
    }
    /// Supply a one-use, tool-owned preview for explicit approval. It replaces
    /// model arguments in the permission prompt only.
    fn explicit_permission_preview(&self, _args: &Value) -> Result<Option<Value>, String> {
        Ok(None)
    }
    /// How this tool may be scheduled against its batch-mates. Defaults to
    /// [`Concurrency::Exclusive`] (the safe default — a tool runs alone unless it
    /// opts into concurrency). Pure read-only tools override this to
    /// [`Concurrency::Shared`] so a batch of reads fans out. See [`Concurrency`].
    fn concurrency(&self) -> Concurrency {
        Concurrency::Exclusive
    }
    /// The same for one call, for a tool whose arguments decide it. A call that
    /// answers [`Concurrency::Shared`] must not write files, and is not recorded
    /// for undo.
    fn concurrency_for(&self, _args: &Value) -> Concurrency {
        self.concurrency()
    }
    /// Whether a call may write files of the project itself. The undo record takes
    /// what changes there during such a call for its work, so a tool that only
    /// waits or keeps its data elsewhere says no.
    fn writes_files(&self) -> bool {
        self.concurrency() == Concurrency::Exclusive
    }
    /// Wall-clock limit on execution after permission is granted.
    fn execute_timeout(&self, _args: &Value) -> std::time::Duration {
        default_tool_timeout()
    }

    async fn execute(&self, tool_call_id: &str, args: Value) -> Result<AgentToolResult, String>;

    /// [`AgentTool::execute`], and maybe a provider projection. The default
    /// attaches none; only the runtime's output-economy wrapper overrides it.
    /// Callers outside the loop should keep using `execute`.
    async fn execute_for_run(
        &self,
        tool_call_id: &str,
        args: Value,
    ) -> Result<ToolExecutionResult, String> {
        self.execute(tool_call_id, args)
            .await
            .map(ToolExecutionResult::plain)
    }

    /// The agent loop's single execution entry point. A tool that takes a while and
    /// prints something overrides this to report it to `progress` as well. Reports
    /// are only shown while the call runs; the result must have everything.
    async fn execute_reporting(
        &self,
        tool_call_id: &str,
        args: Value,
        _progress: ToolProgress,
    ) -> Result<ToolExecutionResult, String> {
        self.execute_for_run(tool_call_id, args).await
    }
}

pub fn tool_def(t: &dyn AgentTool) -> Tool {
    Tool {
        name: t.name().to_string(),
        description: t.description().to_string(),
        parameters: t.parameters(),
    }
}

/// One operator message steered into a running turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteeringMessage {
    /// Caller-chosen id, echoed on [`AgentEvent::SteeringDelivered`] so the
    /// sender can tell which of its messages landed.
    pub id: String,
    pub text: String,
}

/// Why [`SteeringInbox::push`] refused a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteerRefusal {
    /// The run has ended (or decided to end): nothing will read this inbox
    /// again. The sender should send the message as a new turn instead.
    Closed,
    /// [`SteeringInbox::MAX_PENDING`] messages are already waiting.
    Full,
}

/// Mid-turn steering mailbox shared between whoever accepts operator messages
/// (the daemon's steer route) and the agent loop that delivers them.
///
/// The one guarantee: a message `push` accepts is either delivered to the
/// model or handed back by [`SteeringInbox::close`], never silently lost. The
/// loop closes the inbox only through [`SteeringInbox::close_if_idle`], which
/// checks for waiting messages and closes under the same lock, so there is no
/// window where a push is accepted after the loop decided it was done.
#[derive(Debug, Default)]
pub struct SteeringInbox {
    state: std::sync::Mutex<SteeringState>,
    arrived: tokio::sync::Notify,
}

#[derive(Debug, Default)]
struct SteeringState {
    closed: bool,
    pending: std::collections::VecDeque<SteeringMessage>,
}

impl SteeringInbox {
    /// Upper bound on undelivered messages, so a stuck run cannot accumulate
    /// an unbounded backlog.
    pub const MAX_PENDING: usize = 16;

    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SteeringState> {
        // A poisoned lock only means a holder panicked mid-update; the state
        // (a flag and a queue) is still coherent, so keep serving it.
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Queue `message` for delivery at the run's next tool boundary.
    pub fn push(&self, message: SteeringMessage) -> Result<(), SteerRefusal> {
        let mut state = self.lock();
        if state.closed {
            return Err(SteerRefusal::Closed);
        }
        if state.pending.len() >= Self::MAX_PENDING {
            return Err(SteerRefusal::Full);
        }
        state.pending.push_back(message);
        drop(state);
        self.arrived.notify_waiters();
        Ok(())
    }

    /// Returns once a message waits for delivery. It leaves the message there.
    pub async fn message_arrived(&self) {
        loop {
            // Listen before looking, so a message in between counts as well.
            let arrived = self.arrived.notified();
            if !self.lock().pending.is_empty() {
                return;
            }
            arrived.await;
        }
    }

    /// Take everything waiting, oldest first, leaving the inbox open.
    pub fn take_pending(&self) -> Vec<SteeringMessage> {
        self.lock().pending.drain(..).collect()
    }

    /// Close the inbox if nothing is waiting and report whether it is now
    /// closed. `false` means messages are waiting: the caller must not end
    /// the run, but deliver them and continue. Idempotent once closed.
    pub fn close_if_idle(&self) -> bool {
        let mut state = self.lock();
        if state.pending.is_empty() {
            state.closed = true;
        }
        state.closed
    }

    /// Close the inbox unconditionally, returning anything still undelivered.
    pub fn close(&self) -> Vec<SteeringMessage> {
        let mut state = self.lock();
        state.closed = true;
        state.pending.drain(..).collect()
    }

    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }
}

/// Agent configuration controlling the loop.
#[derive(Clone)]
pub struct AgentConfig {
    pub model: Model,
    /// Reasoning effort for this run. `None` leaves the provider's default in
    /// force. `Some(ThinkingLevel::Off)` is an instruction to disable thinking
    /// where the provider can, so it must reach the encoder: several models
    /// think by default and bill for it.
    pub thinking_level: Option<ThinkingLevel>,
    pub stream_options: StreamOptions,
    pub max_turns: u32,
    /// Rounds of this turn that an earlier run has finished on another route, counted as
    /// [`AgentConfig::rounds_of`] does. The history ends with them. They count toward
    /// `max_turns` and
    /// [`AgentRun::model_rounds`](crate::AgentRun::model_rounds).
    pub rounds_done: u32,
    /// The run goes on with a turn that has waited for its provider, so even its first
    /// round is worth long waits.
    pub goes_on: bool,
    /// Total wall-clock ceiling for one provider round attempt, including
    /// request setup and streaming. The idle timeout applies independently.
    pub turn_timeout_secs: Option<u32>,
    pub tools: Vec<Arc<dyn AgentTool>>,
    /// Use bounded discovery for large catalogs on standard tool-call routes.
    /// The input tools must already reflect every session capability ceiling.
    pub tool_discovery: bool,
    /// Offer the permission-gated context tools for this operator turn.
    pub checkpoint_tools: bool,
    /// Provider projection recorded with this session's durable transcript.
    pub context_history: crate::context_checkpoint::ContextHistory,
    pub system_prompt: String,
    pub permission: Arc<dyn PermissionPolicy>,
    /// Session this run belongs to, when known. Every [`AgentEvent`] the loop
    /// emits is stamped with this id so downstream consumers (daemon SSE bridge,
    /// SDK) can route events without re-attaching session context themselves.
    /// `None` for ad-hoc runs (tests, embedded use) that have no session.
    pub session_id: Option<String>,
    /// Optional provider override. When `None` (the production default) the loop
    /// dispatches through [`ocean_protocol::stream_simple`], picking the real
    /// provider from `model.api`. When `Some`, the loop streams from this
    /// provider instead — the injection seam that lets end-to-end tests drive
    /// the real agent loop against a scripted [`Provider`] with no network or
    /// credentials. See `with_provider` and the e2e tests in `tests/`.
    pub provider: Option<Arc<dyn Provider>>,
    /// Messages the operator sends into this run while it is working (mid-turn
    /// steering). The loop delivers whatever is waiting at each tool boundary,
    /// as user messages after that round's tool results, and runs one more
    /// round instead of ending while anything is waiting. `None` (the default,
    /// and every non-interactive run) means the run cannot be steered.
    pub steering: Option<Arc<SteeringInbox>>,
    /// Per-turn consumer of committed code-tool writes (IDE01). When attached,
    /// every [`ToolSideEffect::FileMutation`] a tool produced is handed to it
    /// and, once the batch's results are in the transcript, its deferred note
    /// (if any) is appended as a user message after them, so the model reads it
    /// on the next round. `None` (the default) changes nothing: the tools emit
    /// no mutation effect and the loop adds no message.
    pub mutation_sink: Option<SharedMutationSink>,
    /// Asked after each round for what the model should know about the files it
    /// used. What they say joins the round's runtime note.
    pub listeners: Vec<Arc<dyn RoundListener>>,
    /// The commands of this session that outlive their calls. The loop hands their
    /// results to the model between two rounds.
    pub jobs: Option<Arc<dyn crate::jobs::JobHost>>,
    /// Records what each tool that may write files, and each launch of an outside
    /// program, changes in the project. The edit tools name their files
    /// only when it is also their [`SessionContext::mutation_sink`].
    ///
    /// [`SessionContext::mutation_sink`]: crate::SessionContext::mutation_sink
    pub undo: Option<Arc<crate::undo::Recorder>>,
    /// Keeps what a tool result loses when it is cut to fit the transcript, and
    /// the files a tool returned beside it. Set it only when the run's `read`
    /// resolves `artifact://` against this store: the result links to it.
    pub artifacts: Option<SharedArtifacts>,
    /// Hears of every tool call and can refuse one.
    pub tool_hooks: Option<Arc<dyn crate::ToolHooks>>,
}

impl AgentConfig {
    /// Default total ceiling for a provider round attempt when `turn_timeout_secs` is `None`.
    pub const DEFAULT_TURN_TIMEOUT_SECS: u32 = 1800;
    /// A native provider round delegates an entire coding turn.
    pub const DEFAULT_NATIVE_TURN_TIMEOUT_SECS: u32 = 7200;
    pub const DEFAULT_MAX_TURNS: u32 = 200;

    pub fn new(model: Model, system_prompt: impl Into<String>) -> Self {
        Self {
            model,
            thinking_level: None,
            stream_options: StreamOptions::default(),
            max_turns: Self::DEFAULT_MAX_TURNS,
            rounds_done: 0,
            goes_on: false,
            turn_timeout_secs: None,
            tools: Vec::new(),
            tool_discovery: false,
            checkpoint_tools: false,
            context_history: Default::default(),
            system_prompt: system_prompt.into(),
            permission: Arc::new(AllowAllPolicy),
            session_id: None,
            provider: None,
            steering: None,
            mutation_sink: None,
            listeners: Vec::new(),
            jobs: None,
            undo: None,
            artifacts: None,
            tool_hooks: None,
        }
    }

    /// Let the operator steer this run through `inbox` (see
    /// [`AgentConfig::steering`]).
    pub fn with_steering(mut self, inbox: Arc<SteeringInbox>) -> Self {
        self.steering = Some(inbox);
        self
    }

    /// Attach the deferred consumer of committed code-tool writes (IDE01). See
    /// [`AgentConfig::mutation_sink`].
    pub fn with_mutation_sink(mut self, sink: SharedMutationSink) -> Self {
        self.mutation_sink = Some(sink);
        self
    }

    /// Attach the session id this run belongs to. Stamped onto every emitted
    /// [`AgentEvent`].
    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// How many rounds `answer` counts for: one. A native CLI runs its own rounds inside
    /// of it, and in a turn that limits them (`StreamOptions::native_cli_steps`) each of
    /// its steps is one.
    pub fn rounds_of(&self, answer: &AssistantMessage) -> u32 {
        match &answer.native_run {
            Some(run) if self.stream_options.native_cli_steps.is_some() => run.steps_taken(),
            _ => 1,
        }
    }

    /// Resolved provider round ceiling in seconds (configured value or the default).
    pub fn turn_timeout_secs(&self) -> u32 {
        self.turn_timeout_secs
            .unwrap_or(if self.model.api == "native-cli" {
                Self::DEFAULT_NATIVE_TURN_TIMEOUT_SECS
            } else {
                Self::DEFAULT_TURN_TIMEOUT_SECS
            })
    }

    pub fn with_turn_timeout_secs(mut self, secs: Option<u32>) -> Self {
        self.turn_timeout_secs = secs;
        self
    }

    pub fn with_tools(mut self, tools: Vec<Arc<dyn AgentTool>>) -> Self {
        self.tools = tools;
        self
    }

    pub fn with_tool_discovery(mut self, enabled: bool) -> Self {
        self.tool_discovery = enabled;
        self
    }

    pub fn with_max_turns(mut self, n: u32) -> Self {
        self.max_turns = n;
        self
    }

    pub fn with_permission(mut self, p: Arc<dyn PermissionPolicy>) -> Self {
        self.permission = p;
        self
    }

    pub fn with_thinking(mut self, level: ThinkingLevel) -> Self {
        self.thinking_level = Some(level);
        self
    }

    /// Inject a provider for the loop to stream from instead of the real
    /// `stream_simple` dispatch. The injection seam that lets tests drive the
    /// agent loop end-to-end against a scripted [`Provider`] — no network, no
    /// credentials. Production never sets this (the field stays `None`).
    pub fn with_provider(mut self, provider: Arc<dyn Provider>) -> Self {
        self.provider = Some(provider);
        self
    }
}

/// Which layer is retrying, for [`AgentEvent::ProviderRetrying`].
///
/// Ocean retries in two independent places and they mean different things to an
/// operator: the provider layer never got a response at all, whereas the agent
/// loop is replaying an unfinished provider round. Collapsing them would make "retrying 2/8" ambiguous.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryScope {
    /// `ocean-protocol` is re-issuing the HTTP request.
    Request,
    /// The agent loop is re-running an unfinished provider round.
    Round,
}

impl RetryScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Round => "round",
        }
    }
}

/// What a turn is waiting on, for [`AgentEvent::ProviderWaiting`]. All but the first are
/// about a local model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitPhase {
    /// The disk with the folder of the turn does not answer.
    Folder,
    /// Loading an idle model, before the request can be fitted to its window.
    Load,
    /// Queued at the local model gate for a free slot.
    Gate,
    /// Admitted and sent, waiting for the model's first token.
    FirstToken,
}

impl WaitPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::Load => "load",
            Self::Gate => "gate",
            Self::FirstToken => "first_token",
        }
    }
}

/// Events emitted by the agent loop, mirroring `AgentEvent` in TS.
///
/// Every variant carries a `session_id: Option<String>` — the session the run
/// belongs to, stamped by the loop from [`AgentConfig::session_id`] at every
/// emit site. Downstream consumers (the daemon SSE bridge, the SDK) can route
/// events by this id natively instead of re-attaching session context after the
/// fact. It is `None` only for ad-hoc runs with no session (tests, embedded use).
#[derive(Debug, Clone)]
pub enum AgentEvent {
    /// Latest native usage snapshot, independent of transcript completion.
    NativeUsage {
        session_id: Option<String>,
        usage: ocean_protocol::Usage,
    },
    AgentStart {
        session_id: Option<String>,
    },
    AgentEnd {
        session_id: Option<String>,
        messages: Vec<Message>,
    },
    TurnStart {
        session_id: Option<String>,
    },
    TurnEnd {
        session_id: Option<String>,
    },
    /// A provider round reached a transcript-valid boundary. `messages` contains
    /// only the newly completed assistant/tool-result rows since the previous
    /// checkpoint, in provider-valid order. The session layer persists these
    /// deltas so a later interruption cannot erase an entire long tool chain.
    TurnCheckpoint {
        session_id: Option<String>,
        messages: Vec<Message>,
        context_change: Option<crate::context_checkpoint::ContextChange>,
    },
    /// The provider answered a request; `request` says what it was made of.
    /// Sent before the checkpoint that holds the answer, so the session layer
    /// saves both together.
    RequestMeasured {
        session_id: Option<String>,
        request: crate::RequestMeasure,
    },
    AssistantMessage {
        session_id: Option<String>,
        message: Message,
    },
    UserMessage {
        session_id: Option<String>,
        message: Message,
    },
    /// A steered operator message (see [`AgentConfig::steering`]) was added to
    /// the transcript as a user message at a tool boundary. `id` is the id the
    /// sender gave it; `text` is what the model received.
    SteeringDelivered {
        session_id: Option<String>,
        id: String,
        text: String,
    },
    /// Streaming text chunk while the assistant types.
    TextDelta {
        session_id: Option<String>,
        delta: String,
    },
    /// Streaming thinking chunk.
    ThinkingDelta {
        session_id: Option<String>,
        delta: String,
    },
    ToolExecutionStart {
        session_id: Option<String>,
        tool_call_id: String,
        tool_name: String,
        args: Value,
    },
    /// What a running tool printed, only to be shown until its result is there.
    /// `offset` counts the bytes of `chunk`s sent before this one for the call.
    ToolOutput {
        session_id: Option<String>,
        tool_call_id: String,
        offset: u64,
        chunk: String,
    },
    ToolExecutionEnd {
        session_id: Option<String>,
        tool_call_id: String,
        tool_name: String,
        is_error: bool,
        content: Vec<Content>,
        /// Structured tool-result metadata produced by the tool
        /// (`AgentToolResult.details`): exit codes, counts, perf, etc.
        /// `Value::Null` when the tool produced no structured detail.
        details: Value,
    },
    /// Permission denied for a tool call (the loop appended an error tool result).
    PermissionDenied {
        session_id: Option<String>,
        tool_name: String,
        reason: String,
    },
    /// The turn goes on with `effective`, not with the `requested` model: that
    /// provider was not ready, or a model round failed before it showed anything.
    /// It can come before any round, and more than once in a turn. The text and tool
    /// results shown so far stay valid. Failover keeps unattended loops alive, but
    /// hiding it from an operator who pinned a model is lying.
    ModelRerouted {
        session_id: Option<String>,
        requested: String,
        effective: String,
        reason: String,
    },
    /// The chat stays on its owner's own computers from now on, or no longer.
    LocalOnly {
        session_id: Option<String>,
        local_only: bool,
    },
    /// One login for the provider hit its limit before the request produced
    /// anything, and the same request moved to the next login for that
    /// provider (same model). `from`/`to` are account labels, never
    /// credentials. `resets_in_secs` is when `from` becomes usable again, when
    /// the provider said.
    AccountSwitched {
        session_id: Option<String>,
        provider: String,
        from: String,
        to: String,
        reason: String,
        resets_in_secs: Option<u64>,
    },
    /// A provider call failed transiently and is being retried after `delay_ms`.
    ///
    /// Retries were `tracing::warn!`-only, so a turn on a degraded link could
    /// spend two minutes silently reconnecting while every surface showed an
    /// unchanging "working" — indistinguishable from a hang. An operator reads
    /// that as "the agent is broken" and starts debugging the wrong system.
    /// `scope` distinguishes the provider-layer request retry from the agent
    /// loop's clean-round retry so a surface can tell them apart.
    ProviderRetrying {
        session_id: Option<String>,
        /// The attempt that just failed (1-based).
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        /// Short classified phrase, e.g. "connection failed". Never raw
        /// provider text.
        reason: String,
        scope: RetryScope,
    },
    /// A turn is waiting for its folder, or on a local route at the gate or for its
    /// first token. Sent when the wait starts and again on an interval while it lasts.
    /// Transient status: never written to the durable session log.
    ProviderWaiting {
        session_id: Option<String>,
        phase: WaitPhase,
        elapsed_s: u64,
        /// Rough queue bucket (`"0"`, `"1"`, `"several"`); `None` when unknown
        /// or the queue folder is shared across users.
        ahead: Option<String>,
    },
    /// A hook that the turn waited for stopped something or failed. `message` says so
    /// in one line, without what the hook runs or printed.
    HookRan {
        session_id: Option<String>,
        hook: String,
        event: String,
        result: String,
        message: String,
    },
    /// One line for the person about this turn. The chat has the same line when it is
    /// opened again.
    Notice {
        session_id: Option<String>,
        message: String,
    },
    /// The agent wants the client to mount or update an interactive component.
    /// Clients maintain a component registry per session.
    Render {
        session_id: Option<String>,
        id: String,
        kind: String,
        props: Value,
        replace: bool,
    },
    /// The agent wants the client to remove a previously rendered component.
    Unmount {
        session_id: Option<String>,
        id: String,
    },
    /// A browser tool started (`active: true`) or browser work wound down
    /// (`active: false`). Drives the extension side-panel auto-focus handoff.
    BrowserActivity {
        session_id: Option<String>,
        active: bool,
    },
    /// The agent applied one or more validated `surface_patch` operations to a
    /// canvas. The daemon stamps each patch into a
    /// `SurfacePatchEnvelope` and relays it onto `/v1/agent/events` as
    /// `AgentTurnEvent::SurfacePatch`, scoped to this session.
    SurfacePatch {
        session_id: Option<String>,
        canvas_id: String,
        patches: Vec<ocean_agent_sdk::surface::SurfacePatch>,
    },
    /// The agent emitted a validated `slack_canvas` op (OCEAN-214 ph2). The agent
    /// loop forwards it onto the event bus scoped to this session; the Slack canvas
    /// bridge (`ocean-agents`, a later phase) consumes it and round-trips to the
    /// Slack Canvas API. Mirrors [`AgentEvent::SurfacePatch`].
    SlackCanvas {
        session_id: Option<String>,
        op: ocean_agent_sdk::slack_canvas::SlackCanvasOp,
    },
}

impl AgentEvent {
    /// Whether the daemon relays this variant onto the client wire
    /// (`/v1/agent/events`). This is the single source of truth for that
    /// decision: `ocean-agent` forwards to its event sink exactly the events
    /// for which this is `true`, and the daemon turn bridge's exhaustive match
    /// is tested against it (`turn_bridge_relays_exactly_the_wire_relayed_variants`).
    ///
    /// The `false` variants (OCEAN-373) are run/turn markers the daemon covers
    /// itself, message payloads already streamed as deltas, or `TurnCheckpoint`
    /// durability deltas that `ocean-agent` persists. `AgentEnd` carries the
    /// whole history, so never forwarding it matters (bounded turn event
    /// channel proposal, slice 2).
    ///
    /// No wildcard: a new variant must be classified here, and the bridge's
    /// match forces the matching wire decision in `ocean-daemon`. When in doubt,
    /// `true` is the safe answer — the bridge then decides.
    pub fn is_wire_relayed(&self) -> bool {
        match self {
            AgentEvent::TextDelta { .. }
            | AgentEvent::ThinkingDelta { .. }
            | AgentEvent::ToolExecutionStart { .. }
            | AgentEvent::ToolOutput { .. }
            | AgentEvent::ToolExecutionEnd { .. }
            | AgentEvent::PermissionDenied { .. }
            | AgentEvent::ModelRerouted { .. }
            | AgentEvent::LocalOnly { .. }
            | AgentEvent::AccountSwitched { .. }
            | AgentEvent::ProviderRetrying { .. }
            | AgentEvent::ProviderWaiting { .. }
            | AgentEvent::HookRan { .. }
            | AgentEvent::Notice { .. }
            | AgentEvent::Render { .. }
            | AgentEvent::Unmount { .. }
            | AgentEvent::BrowserActivity { .. }
            | AgentEvent::SurfacePatch { .. }
            | AgentEvent::SlackCanvas { .. }
            | AgentEvent::SteeringDelivered { .. } => true,
            AgentEvent::NativeUsage { .. }
            | AgentEvent::AgentStart { .. }
            | AgentEvent::AgentEnd { .. }
            | AgentEvent::TurnStart { .. }
            | AgentEvent::TurnEnd { .. }
            | AgentEvent::TurnCheckpoint { .. }
            | AgentEvent::RequestMeasured { .. }
            | AgentEvent::AssistantMessage { .. }
            | AgentEvent::UserMessage { .. } => false,
        }
    }

    /// The session this event belongs to, if the run had one.
    pub fn session_id(&self) -> Option<&str> {
        match self {
            AgentEvent::NativeUsage { session_id, .. }
            | AgentEvent::AgentStart { session_id }
            | AgentEvent::AgentEnd { session_id, .. }
            | AgentEvent::TurnStart { session_id }
            | AgentEvent::TurnEnd { session_id }
            | AgentEvent::TurnCheckpoint { session_id, .. }
            | AgentEvent::RequestMeasured { session_id, .. }
            | AgentEvent::AssistantMessage { session_id, .. }
            | AgentEvent::UserMessage { session_id, .. }
            | AgentEvent::SteeringDelivered { session_id, .. }
            | AgentEvent::TextDelta { session_id, .. }
            | AgentEvent::ThinkingDelta { session_id, .. }
            | AgentEvent::ToolExecutionStart { session_id, .. }
            | AgentEvent::ToolOutput { session_id, .. }
            | AgentEvent::ToolExecutionEnd { session_id, .. }
            | AgentEvent::PermissionDenied { session_id, .. }
            | AgentEvent::ModelRerouted { session_id, .. }
            | AgentEvent::LocalOnly { session_id, .. }
            | AgentEvent::AccountSwitched { session_id, .. }
            | AgentEvent::ProviderRetrying { session_id, .. }
            | AgentEvent::ProviderWaiting { session_id, .. }
            | AgentEvent::HookRan { session_id, .. }
            | AgentEvent::Notice { session_id, .. }
            | AgentEvent::Render { session_id, .. }
            | AgentEvent::Unmount { session_id, .. }
            | AgentEvent::BrowserActivity { session_id, .. }
            | AgentEvent::SurfacePatch { session_id, .. }
            | AgentEvent::SlackCanvas { session_id, .. } => session_id.as_deref(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_protocol::Model;

    /// The run markers and session-layer deltas are not wire-relayed; everything
    /// that carries client-visible output is. Full parity with the daemon bridge is
    /// pinned in `ocean-daemon` against the real bridge.
    #[test]
    fn wire_relay_classification_pins_the_ocean_373_filter() {
        let message = ocean_protocol::Message::user_text("x");
        let not_relayed = [
            AgentEvent::AgentStart { session_id: None },
            AgentEvent::AgentEnd {
                session_id: None,
                messages: vec![message.clone()],
            },
            AgentEvent::TurnStart { session_id: None },
            AgentEvent::TurnEnd { session_id: None },
            AgentEvent::TurnCheckpoint {
                session_id: None,
                messages: vec![message.clone()],
                context_change: None,
            },
            AgentEvent::RequestMeasured {
                session_id: None,
                request: Default::default(),
            },
            AgentEvent::AssistantMessage {
                session_id: None,
                message: message.clone(),
            },
            AgentEvent::UserMessage {
                session_id: None,
                message,
            },
        ];
        for ev in &not_relayed {
            assert!(!ev.is_wire_relayed(), "{ev:?}");
        }
        let relayed = [
            AgentEvent::SteeringDelivered {
                session_id: None,
                id: "s".into(),
                text: "t".into(),
            },
            AgentEvent::TextDelta {
                session_id: None,
                delta: "d".into(),
            },
            AgentEvent::ToolOutput {
                session_id: None,
                tool_call_id: "c".into(),
                offset: 0,
                chunk: "o".into(),
            },
            AgentEvent::ToolExecutionEnd {
                session_id: None,
                tool_call_id: "c".into(),
                tool_name: "bash".into(),
                is_error: false,
                content: vec![],
                details: Value::Null,
            },
            AgentEvent::PermissionDenied {
                session_id: None,
                tool_name: "write".into(),
                reason: "no".into(),
            },
        ];
        for ev in &relayed {
            assert!(ev.is_wire_relayed(), "{ev:?}");
        }
    }

    fn cfg() -> AgentConfig {
        AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
    }

    #[test]
    fn turn_timeout_defaults_to_1800s_when_unset() {
        let c = cfg();
        assert_eq!(c.turn_timeout_secs, None, "field starts unset");
        assert_eq!(
            c.turn_timeout_secs(),
            AgentConfig::DEFAULT_TURN_TIMEOUT_SECS,
            "unset resolves to the default"
        );
        assert_eq!(AgentConfig::DEFAULT_TURN_TIMEOUT_SECS, 1800);
    }

    #[test]
    fn native_timeout_default_and_explicit_override() {
        let mut c = cfg();
        c.model.api = "native-cli".into();
        assert_eq!(c.turn_timeout_secs(), 7200);
        assert_eq!(
            c.with_turn_timeout_secs(Some(2400)).turn_timeout_secs(),
            2400
        );
    }

    #[test]
    fn with_turn_timeout_secs_overrides_the_default() {
        let c = cfg().with_turn_timeout_secs(Some(45));
        assert_eq!(c.turn_timeout_secs, Some(45));
        assert_eq!(
            c.turn_timeout_secs(),
            45,
            "explicit value wins over default"
        );
    }

    #[test]
    fn with_turn_timeout_secs_none_falls_back_to_default() {
        // Passing None (e.g. OCEAN_TURN_TIMEOUT_SECS unset upstream) must keep
        // the resolved deadline at the default, never zero.
        let c = cfg().with_turn_timeout_secs(None);
        assert_eq!(
            c.turn_timeout_secs(),
            AgentConfig::DEFAULT_TURN_TIMEOUT_SECS
        );
    }

    /// The counter is process-wide and shared with other tests, so every check
    /// below is relative (ordering, distinctness, equality) — never an absolute
    /// id value.
    #[test]
    fn next_mutation_id_strictly_increases() {
        let first = next_mutation_id();
        let second = next_mutation_id();
        assert!(
            second > first,
            "second mint {second} must exceed first {first}"
        );
    }

    #[test]
    fn file_mutation_effect_copies_path_and_mints_distinct_ids() {
        let path = Path::new("/tmp/ocean/file_mutated_probe.rs");
        let ToolSideEffect::FileMutation {
            path: first_path,
            mutation_id: first_id,
        } = file_mutated(path)
        else {
            panic!("file_mutated must return a FileMutation");
        };
        let ToolSideEffect::FileMutation {
            path: second_path,
            mutation_id: second_id,
        } = file_mutated(path)
        else {
            panic!("file_mutated must return a FileMutation");
        };
        assert_eq!(first_path, path, "effect must carry the given path");
        assert_eq!(second_path, path, "each call copies the path again");
        assert_ne!(first_id, second_id, "two calls must mint distinct ids");
    }

    #[test]
    fn mutation_ids_minted_across_threads_are_all_distinct() {
        const THREADS: usize = 4;
        const PER_THREAD: usize = 64;
        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            handles.push(std::thread::spawn(|| {
                (0..PER_THREAD)
                    .map(|_| next_mutation_id())
                    .collect::<Vec<_>>()
            }));
        }
        let mut ids = Vec::with_capacity(THREADS * PER_THREAD);
        for handle in handles {
            ids.extend(handle.join().expect("minting thread must not panic"));
        }
        let total = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), total, "concurrent mints must never share an id");
    }

    /// `plain` is the only constructor an external [`AgentTool`] can reach, so
    /// it must carry the ordinary result through unchanged and attach no
    /// provider projection (a projection needs an artifact lease only the
    /// runtime's output-economy wrapper can mint).
    #[test]
    fn plain_result_carries_no_projection_and_keeps_the_raw_result() {
        let raw = AgentToolResult {
            content: vec![Content::text("plain body")],
            details: serde_json::json!({"probe": 1}),
            terminate: true,
            ..Default::default()
        };
        let wrapped = ToolExecutionResult::plain(raw.clone());

        assert!(
            !wrapped.has_provider_projection(),
            "plain() must attach no provider projection"
        );
        assert!(
            wrapped.provider_content().is_none(),
            "no provider content without a projection"
        );
        assert!(
            wrapped.recovery_artifact_id().is_none(),
            "no recovery artifact without a projection"
        );

        let borrowed = wrapped.result();
        assert_eq!(
            borrowed.content, raw.content,
            "result() must borrow the exact raw result"
        );
        assert_eq!(borrowed.details, raw.details, "raw details must survive");
        assert!(borrowed.terminate, "raw terminate flag must survive");

        let taken = wrapped.into_result();
        assert_eq!(
            taken.content, raw.content,
            "into_result() must return the exact raw result"
        );
        assert_eq!(taken.details, raw.details);
        assert!(taken.terminate);
    }

    /// Builds a projected result whose lease pins `raw_text` in a fresh store.
    /// The store is returned so the pinned artifact outlives the assertions.
    fn projected(raw_text: &str, projected_text: &str) -> (ToolExecutionResult, SharedArtifacts) {
        let store = crate::artifacts::new_shared();
        let lease = crate::artifacts::PinBudget::default()
            .pin(&store, "bash", raw_text.to_string())
            .expect("pin");
        let wrapped = ToolExecutionResult::with_projection(
            AgentToolResult::text(raw_text),
            ProviderProjection {
                content: vec![Content::text(projected_text)],
                lease,
            },
        );
        (wrapped, store)
    }

    #[test]
    fn projected_result_reports_projection_and_the_lease_id() {
        let (wrapped, _store) = projected("RAW-BODY", "PROJECTED-BODY");

        assert!(
            wrapped.has_provider_projection(),
            "with_projection() must attach a provider projection"
        );
        let id = wrapped
            .recovery_artifact_id()
            .expect("projection pins a recovery artifact");
        assert!(!id.is_empty(), "lease id must be a real artifact id");
        let projection = wrapped.projection.as_ref().expect("projection");
        assert_eq!(id, projection.lease.id(), "id must be the lease id");
        assert_eq!(
            wrapped.provider_content().expect("provider content"),
            [Content::text("PROJECTED-BODY")].as_slice()
        );
        assert_eq!(
            wrapped.result().content,
            vec![Content::text("RAW-BODY")],
            "the raw result stays the authority"
        );
    }

    #[test]
    fn into_parts_returns_the_raw_result_and_the_projection() {
        let (wrapped, _store) = projected("RAW-BODY", "PROJECTED-BODY");
        let lease_id = wrapped.recovery_artifact_id().expect("id").to_string();

        let (result, projection) = wrapped.into_parts();

        assert_eq!(result.content, vec![Content::text("RAW-BODY")]);
        let projection = projection.expect("projected result yields Some(projection)");
        assert_eq!(projection.content, vec![Content::text("PROJECTED-BODY")]);
        assert_eq!(projection.lease.id(), lease_id);
    }

    #[test]
    fn into_parts_on_a_plain_result_has_no_projection() {
        let wrapped = ToolExecutionResult::plain(AgentToolResult::text("plain body"));

        let (result, projection) = wrapped.into_parts();

        assert_eq!(result.content, vec![Content::text("plain body")]);
        assert!(projection.is_none(), "plain() must yield no projection");
    }

    #[test]
    fn debug_output_flags_the_projection_but_never_prints_content() {
        let (wrapped, _store) = projected("RAW-SECRET-TEXT", "PROJECTED-SECRET-TEXT");

        let debug = format!("{wrapped:?}");

        assert!(
            debug.contains("has_provider_projection: true"),
            "debug must report the projection flag: {debug}"
        );
        assert!(
            !debug.contains("RAW-SECRET-TEXT"),
            "raw text leaked: {debug}"
        );
        assert!(
            !debug.contains("PROJECTED-SECRET-TEXT"),
            "projected text leaked: {debug}"
        );
    }

    /// The JSON Schema `tool_def` must copy from the tool verbatim.
    fn echo_schema() -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "description": "Text to echo back to the caller."
                }
            },
            "required": ["text"]
        })
    }

    /// Minimal [`AgentTool`] fixture: a name, a description and one schema
    /// value. `execute` is never called here; it only satisfies the trait.
    struct EchoTool;

    #[async_trait]
    impl AgentTool for EchoTool {
        fn name(&self) -> &str {
            "echo"
        }

        fn description(&self) -> &str {
            "Echoes the given text back to the caller."
        }

        fn parameters(&self) -> Value {
            echo_schema()
        }

        async fn execute(
            &self,
            _tool_call_id: &str,
            _args: Value,
        ) -> Result<AgentToolResult, String> {
            Ok(AgentToolResult::text("ok"))
        }
    }

    #[test]
    fn tool_def_copies_name_description_and_parameters_exactly() {
        let def = tool_def(&EchoTool);
        assert_eq!(def.name, "echo", "name must match name()");
        assert_eq!(
            def.description, "Echoes the given text back to the caller.",
            "description must match description()"
        );
        assert_eq!(
            def.parameters,
            echo_schema(),
            "parameters must match parameters() exactly"
        );
    }
}
