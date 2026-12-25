//! Actions — the single mutation channel (Elm/TEA). Components emit actions;
//! `App::update` and each component's `update` consume them. Nothing mutates
//! state outside of an action.

use std::{path::PathBuf, sync::Arc};

use ocean_agent_sdk::{AgentSessionId, AgentTurnEvent, ThinkingLevel};
use ocean_core::{HandoffFile, RequestId, SessionGoal, SessionGoalUpdate};

use super::inspect;

/// An operator answer to an interactive component card, posted to the daemon
/// as a component event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComponentAnswer {
    Confirm(bool),
    /// `selected` is option ids. `other` is free text from an `allow_other`
    /// row; it is omitted from the payload when absent.
    Choice {
        selected: Vec<String>,
        other: Option<String>,
    },
}

impl ComponentAnswer {
    /// Component kind this answer targets; also the notice prefix on failure.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Confirm(_) => "confirm",
            Self::Choice { .. } => "choice",
        }
    }

    /// The `event` object for `POST /v1/component/event`.
    pub fn event(&self) -> serde_json::Value {
        match self {
            Self::Confirm(confirmed) => serde_json::json!({
                "type": "confirm_response",
                "payload": { "confirmed": confirmed },
            }),
            Self::Choice { selected, other } => {
                let mut event = serde_json::json!({
                    "type": "choice_response",
                    "payload": { "selected": selected },
                });
                if let Some(other) = other {
                    event["payload"]["other"] = serde_json::Value::String(other.clone());
                }
                event
            }
        }
    }
}

/// A workbench navigation target — a pane or center surface. Emitted by the `/`
/// palette so chat never reaches into the app's private `Focus`/`Center`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Sessions,
    Files,
    Flow,
    Graph,
    Terminal,
}

/// Provider login target for `/login`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginTarget {
    /// Claude Code / Claude subscription OAuth.
    Claude(Option<String>),
    /// Codex / ChatGPT subscription OAuth.
    Codex(Option<String>),
    /// ChatGPT plan OAuth for the public Responses API.
    ChatGptPlan(Option<String>),
}

/// Sibling surface targeted by `/web` or `/desk`. The handoff opens the
/// currently bound session — the exact same chat — in that surface,
/// addressed by session id (`?session=<id>` on the PWA; the
/// `ocean://session/<id>` deep link on the Tauri desktop app).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceTarget {
    /// Browser PWA served by `ocean-surface-proxy`.
    Web,
    /// Tauri desktop app (registers the `ocean://` scheme with the OS).
    Desktop,
}

/// A typed health source — the daemon liveness probe and the SSE transport
/// are tracked independently so a recovery clears only its own source
/// (`status::Health`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthSource {
    /// The periodic `GET /health` probe (plus autostart outcomes).
    Daemon,
    /// The scoped `/v1/agent/events` SSE stream.
    Sse,
}

/// A compact request failure. `transcript_may_have_changed` is true when the
/// daemon may have committed compaction but the TUI could not reload it; the
/// app must then block new turns for that session rather than display stale
/// history as if it were authoritative.
#[derive(Debug, Clone)]
pub struct CompactFailure {
    pub message: String,
    pub transcript_may_have_changed: bool,
}

/// What to do with a message that a shared room refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settle {
    Retry,
    Discard,
}

#[derive(Debug, Clone)]
pub enum Action {
    /// Redraw requested (coalesced with the render tick).
    Render,
    /// Quit the app.
    Quit,
    /// `/restart` — reopen this chat on the installed ocean binary and daemon.
    /// The run loop performs it; chat does not check busy or cancel the turn.
    Restart,
    /// A streamed agent event arrived from the daemon SSE. Boxed — it's much
    /// larger than the other variants and rides a hot channel.
    AgentEvent(Box<AgentTurnEvent>),
    /// Authoritative daemon-wide Observatory baseline for the read-only
    /// workflow graph. Boxed because snapshots may contain many nodes/edges.
    ObservatorySnapshot(Box<ocean_observatory::ObservatorySnapshot>),
    /// One cursor-ordered Observatory lifecycle event after the baseline.
    ObservatoryEvent(Box<ocean_observatory::EventEnvelope>),
    /// Observatory continuity was lost; retain the last graph but mark it stale
    /// until the client obtains a fresh snapshot.
    ObservatoryDisconnected,
    /// Latest `GET /v1/running` for the FLOW rail.
    FlowRunning(Result<crate::shell::running::RunningList, crate::shell::running::NoList>),
    /// Latest `GET /v1/host-sessions` for the FLOW rail.
    FlowPrograms(Vec<crate::shell::running::ProgramSession>),
    /// Latest `GET /v1/host` sample of the daemon machine for the FLOW rail;
    /// `None` when the daemon did not answer one.
    FlowHost(Option<Box<crate::shell::flow_panel::HostStatus>>),
    /// Latest AgentsWorld counts for the FLOW rail; `None` hides the line.
    FlowFactory(Option<crate::shell::flow_panel::FactoryCounts>),
    /// Open a chat from the FLOW rail. Without a known folder the workspace
    /// stays where it is.
    OpenChat {
        id: AgentSessionId,
        folder: Option<PathBuf>,
    },
    /// Go on with another program's session in the terminal pane.
    ResumeProgram {
        folder: PathBuf,
        command: String,
    },
    /// Take one entry off the list of what needs a person.
    SeeEntry(String),
    /// Show the workflow graph in the center.
    OpenWorkflowGraph,
    /// Reader-controlled workflow graph navigation reduced through the Elm loop.
    WorkflowGraphCommand(crate::shell::workflow_graph::WorkflowGraphCommand),
    /// Session was minted/adopted; scope the stream to it.
    SessionBound(AgentSessionId),
    /// An event from the currently bound scoped stream. Binding and stream
    /// generations prevent A→B→A rebinding or a post-sync resubscribe from
    /// accepting queued envelopes from a superseded task.
    BoundAgentEvent {
        session_id: AgentSessionId,
        binding_generation: u64,
        stream_generation: u64,
        event: Box<AgentTurnEvent>,
    },
    /// The scoped stream transport lost continuity. The task reconnects from
    /// its last event id; derived projections still invalidate immediately.
    BoundAgentStreamGap {
        session_id: AgentSessionId,
        binding_generation: u64,
        stream_generation: u64,
    },
    /// The daemon rejected a replay anchor or reported live lag. The client
    /// must stop that stream and obtain a fresh synchronized snapshot/fence.
    BoundAgentReplayResetRequired {
        session_id: AgentSessionId,
        binding_generation: u64,
        stream_generation: u64,
    },
    /// Compatibility/internal action delivered to components only after the
    /// app validates a bound stream generation.
    AgentStreamGap(AgentSessionId),
    /// Submit the composer's current text as a new turn.
    SubmitPrompt {
        submission_id: u64,
        prompt: String,
    },
    /// Steer an active turn with operator guidance while the agent is busy.
    Steer {
        text: String,
    },
    /// Async completion of a steer request for `session_id` under
    /// `binding_generation` and `turn_generation`: the daemon's `steer_id`,
    /// or why it did not land.
    SteerFinished {
        session_id: AgentSessionId,
        binding_generation: u64,
        turn_generation: u64,
        text: String,
        result: Result<String, super::client::SteerError>,
    },
    SubmitProjectCommand {
        submission_id: u64,
        prompt: String,
        intent: ocean_agent_sdk::ProjectCommandIntent,
    },
    ProjectCommandsLoaded {
        workspace: String,
        generation: u64,
        catalog: ocean_agent_sdk::ProjectCommandCatalog,
    },
    /// `/goal` — show the bound session's goal (`None`) or change it.
    Goal(Option<SessionGoalUpdate>),
    /// The daemon's answer to a [`Action::Goal`]: the goal as now stored.
    GoalFinished {
        session_id: AgentSessionId,
        update: Option<SessionGoalUpdate>,
        result: Result<Option<SessionGoal>, String>,
    },
    /// `/handoff [note]` — write a handover of the bound session. In a new
    /// chat, start it from the newest one in the workspace instead.
    Handoff(String),
    /// The daemon's answer to a [`Action::Handoff`] run in `session_id`.
    HandoffFinished {
        session_id: Option<AgentSessionId>,
        note: String,
        result: Result<Option<HandoffFile>, String>,
    },
    /// The chat came near the first message that is loaded.
    LoadOlder(ocean_core::TranscriptCursor),
    /// The messages before the one it names, or why there are none.
    OlderLoaded {
        session_id: AgentSessionId,
        before: ocean_core::TranscriptCursor,
        result: Result<Box<ocean_core::SessionDetail>, String>,
    },
    /// `/compact` — ask the daemon to atomically compact the bound session.
    CompactSession,
    /// Async completion of compaction. Session id plus binding/operation
    /// generations prevent stale A→B→A or earlier-operation completions from
    /// replacing the current chat.
    CompactFinished {
        session_id: AgentSessionId,
        binding_generation: u64,
        operation_generation: u64,
        result: Result<ocean_core::CompactResponse, CompactFailure>,
    },
    /// Refresh-only recovery after compaction may have committed without a
    /// usable response, or after an SSE replay reset required a new baseline.
    CompactReloadFinished {
        session_id: AgentSessionId,
        binding_generation: u64,
        operation_generation: u64,
        result: Result<ocean_core::SessionSyncResponse, CompactFailure>,
    },
    /// Esc while a turn is active — cancel the daemon request identified by
    /// the bound stream's authoritative `TurnStarted.turn_id`.
    InterruptTurn,
    /// Ctrl+Enter (or Esc as fallback) while a turn is active with composer
    /// text: cancel the running turn, then submit `prompt` as the next turn.
    #[allow(dead_code)] // Follow-up App wiring task reads `prompt` in App::dispatch.
    InterruptAndSend {
        prompt: String,
    },
    /// Async completion of an interrupt request. Busy remains authoritative
    /// until the daemon emits `TurnFinished`.
    InterruptFinished(Result<String, String>),
    /// A non-fatal error to surface in the status line.
    Error(String),
    /// A turn (or its session mint) could not be sent even after the daemon-blip
    /// retry window. The chat unwinds its busy state, surfaces the error in the
    /// transcript, and restores `prompt` to the composer so nothing typed is lost.
    TurnSendFailed {
        submission_id: u64,
        prompt: String,
        err: String,
    },
    /// The daemon rejected a tagged optimistic submission because this session
    /// already has an admitted operation. Roll back only that local echo,
    /// preserve its prompt, and keep the composer latched until authoritative
    /// stream/snapshot state proves the active turn finished.
    TurnSessionBusy {
        submission_id: u64,
        session_id: AgentSessionId,
        binding_generation: u64,
        prompt: String,
    },
    /// The turn POST was accepted. Clears only the matching optimistic
    /// submission tag; the stream remains authoritative for turn completion.
    TurnAccepted {
        submission_id: u64,
        turn_id: ocean_agent_sdk::AgentTurnId,
    },
    /// The answer to the turn POST came late, and the turn has ended already. If a
    /// restart ended it, no stream will tell, so the session has to be read again.
    TurnEndedUnheard {
        submission_id: u64,
        session_id: AgentSessionId,
    },
    /// The turn POST may have reached the daemon, and no try got an answer.
    /// The daemon may already be executing it, so do NOT restore the prompt or
    /// offer an automatic retry that could duplicate side effects.
    TurnOutcomeUnknown {
        submission_id: u64,
        /// Originating session identity survives a UI rebind while the POST
        /// future is still pending, so uncertainty cannot be dropped on A→B.
        session_id: AgentSessionId,
        err: String,
    },
    /// Best-effort activity probe used on resume and after a busy rejection.
    /// A synchronized snapshot proves the old turn is finished; an active-lane
    /// conflict proves the composer must remain latched while SSE continues.
    SessionActivityProbeFinished {
        session_id: AgentSessionId,
        binding_generation: u64,
        probe_generation: u64,
        after_busy_rejection: bool,
        active_was_observed: bool,
        result: Result<ocean_core::SessionSyncResponse, CompactFailure>,
    },
    /// Transient status message. COMPATIBILITY PATH for slash-command and
    /// notice producers — health transitions use the typed
    /// [`Action::HealthDegraded`]/[`Action::HealthRecovered`] variants instead
    /// so recovery/failure/acknowledgement can no longer overwrite one another.
    Status(String),
    /// A health source became degraded with a terse condition. Persists until
    /// the SAME source recovers; unrelated notices never clear it.
    HealthDegraded {
        source: HealthSource,
        condition: String,
    },
    /// A health source recovered. Clears only that source; success is never
    /// rendered as text.
    HealthRecovered(HealthSource),
    InstalledUpdateNotice(Option<String>),
    /// Navigate the workbench to a pane/center surface — emitted by the `/`
    /// palette so chat never reaches into the app's private Focus/Center.
    Navigate(Nav),
    /// `/new` — drop the bound session so the next turn mints a fresh one
    /// (stays in the current active project).
    NewSession,
    /// Operator intent to start a new session. While a turn is active, App
    /// retains the current binding and settles the exact daemon request before
    /// emitting `NewSession`/`NewSessionInProject`.
    RequestNewSession {
        cwd: Option<PathBuf>,
    },
    /// A cancellation POST is only an acknowledgement; it is not proof that
    /// execution stopped. Carry the full originating binding/request identity
    /// so stale completions cannot affect a later session.
    NewSessionCancelFinished {
        generation: u64,
        session_id: AgentSessionId,
        binding_generation: u64,
        request_id: RequestId,
        result: Result<String, String>,
    },
    /// Fenced session reconciliation used only to prove a pending `/new` is
    /// safe to unbind after the cancel request has settled or lost its event.
    NewSessionSyncFinished {
        generation: u64,
        session_id: AgentSessionId,
        binding_generation: u64,
        result: Result<ocean_core::SessionSyncResponse, CompactFailure>,
    },
    /// `/web` / `/desk` — open the bound session's chat in a sibling surface.
    /// The app owns the session id and the OS handoff; chat emits the intent.
    OpenInSurface(SurfaceTarget),
    /// `/beam` — hand the bound session to ANOTHER device. With a published web
    /// surface the app copies the session's URL there and follows up with
    /// [`Action::BeamReady`] so chat renders the scannable QR + link. Without
    /// one it opens `/connect`.
    BeamSession,
    /// Follow-up to [`Action::BeamSession`] carrying the resolved URL. Chat
    /// owns the QR rendering (pure half-block encoding) and transcript push.
    BeamReady {
        url: String,
    },
    /// `+ new` on a project header in the rail: start a fresh session AND
    /// re-root the workbench (cwd for turns, file tree, graph) to `cwd`.
    NewSessionInProject {
        cwd: PathBuf,
    },
    /// Put the given text on the system clipboard, as `/copy` does the last reply.
    CopyToClipboard(String),
    /// `/model <id>` — optimistically select a model, then persist it through
    /// the daemon's session-config authority when a session is bound.
    SetModel(String),
    SetSessionTitle(String),
    SessionTitleWaiting {
        session_id: AgentSessionId,
        generation: u64,
    },
    SessionTitleResolved {
        session_id: AgentSessionId,
        generation: u64,
        result: Result<crate::shell::client::SessionTitleResponse, String>,
    },
    /// Authoritative completion of a session model GET/PATCH. Generation guards
    /// prevent a late load or save from overwriting a newer selection/session.
    SessionModelResolved {
        session_id: AgentSessionId,
        generation: u64,
        requested: Option<String>,
        result: Result<crate::shell::client::SessionConfigResponse, String>,
    },
    /// A revisioned config event independently proved a local model pin durable.
    /// Enqueued behind any config events the stream task already published so a
    /// newer authority wins before this exact barrier may release.
    FinalizeObservedModelPin {
        session_id: AgentSessionId,
        model: String,
        config_revision: u64,
        queue_pause_generation: u64,
    },
    /// `/thinking <level>` — override the thinking level for subsequent turns
    /// this session (`None` = daemon default; rides `AgentTurnRequest`).
    SetThinking(Option<ThinkingLevel>),
    /// `/login [claude|codex|chatgpt] [label]` — open a browser provider OAuth flow.
    Login(LoginTarget),
    /// Terminal status of an async `/login` OAuth flow (begin → browser → token
    /// exchange). Lands the final success/failure message in the status line and
    /// clears the `login_in_flight` guard so a fresh login can start.
    LoginDone(String),
    /// `/settings` — open the app's settings overlay (panel toggles, dock
    /// height, live session info).
    OpenSettings,
    /// `/permissions` — open the daemon-owned three-state approval picker.
    OpenPermissions,
    /// Initial GET for the permission picker completed.
    PermissionSettingsLoaded(Result<ocean_core::PermissionSettingsResponse, String>),
    /// POST after selecting a permission mode completed.
    PermissionModeSaved(Result<ocean_core::PermissionSettingsResponse, String>),
    /// `/providers` (or bare `/login`) — open the provider auth popup. Lists
    /// every provider with its live auth status; Enter triggers OAuth login
    /// (Claude/Codex) or inline API-key entry (GLM, DeepSeek, Kimi, …).
    OpenProviders,
    /// `/models` (or bare `/model`) — open the model picker overlay. The list
    /// is fetched fresh from the daemon so it reflects the REAL registry and
    /// per-model readiness, not a hardcoded menu.
    OpenModels,
    /// `/advisor` — open the per-session advisor picker (an "off" row + the
    /// ready models). The pick rides subsequent turns as a per-turn advisor
    /// override, toggling the second-opinion reviewer without editing
    /// `ocean.toml`.
    OpenAdvisor,
    /// `/memory` — open the retained-memory browser (fetched from the daemon's
    /// long-term store). Read/search view of what the agent has remembered.
    OpenMemory,
    /// `/rewind` — take back what a turn changed in the project.
    Rewind(super::app::rewind::RewindAction),
    /// A chat that waits until a provider can serve it.
    ProviderWait(super::app::provider_wait::WaitAction),
    /// `/connect` — let a phone or laptop use Ocean.
    Connect(super::app::connect::ConnectAction),
    /// `/devices` — the connected phones and laptops.
    Devices(super::app::devices::DevicesAction),
    /// `/logout` — sign out of a provider.
    Logout(super::app::logout::LogoutAction),
    /// `/resume` — open the resume picker. `/sessions` still focuses the rail.
    OpenResume,
    /// The async `GET /v1/memory` fetch for the browser came back.
    MemoryLoaded {
        entries: Vec<crate::shell::client::MemoryEntry>,
    },
    /// `/jobs stop <number>`: stop one command in the background. `None`: stop all
    /// that the chat has, which is what `/stop` means where no turn runs.
    StopJobs(Option<i64>),
    /// `/context`, `/diff`, `/spend`, `/extensions`, `/jobs`, `/rules` or `/lsp` —
    /// open the read-only panel and ask the daemon what it shows.
    Inspect(inspect::Topic),
    /// `/mcp [command]` — run it as `ocean mcp` would, and show in the panel what
    /// it says.
    Mcp(String),
    /// The daemon's answer for the panel opened as number `request`.
    InspectLoaded {
        request: u64,
        answer: Result<Arc<inspect::Answer>, String>,
    },
    /// `/image [path]` — open the full-screen image viewer on `path` (bare =
    /// the newest image referenced in the chat). The raw path is resolved
    /// against the workspace by the app; the pixels render via kitty graphics.
    ViewImage(String),
    /// `/cd [path]` — re-root the workbench at `path` so new turns mint against
    /// it and the file tree, graph, and `@` picker follow. The raw string is
    /// resolved (`~`, relative-to-current-root) and validated by the app, which
    /// owns the workspace root; empty means "report where we are".
    SwitchProject(String),
    /// The async `GET /v1/models` fetch for the picker came back.
    ModelsLoaded(crate::shell::client::ModelsResponse),
    ModelPullProgress(uuid::Uuid, String),
    ModelPullFinished {
        notice: Option<String>,
        catalog: Option<crate::shell::client::ModelsResponse>,
    },
    ModelsFetchFailed(String),
    ModelLoadStarted {
        route: String,
        result: Result<(), String>,
    },
    ModelLoadPolled(Result<crate::shell::client::ModelsResponse, String>),
    /// Image capture/loading completed. Images queue on the composer and are
    /// attached to the next submitted turn through `AgentTurnRequest.images`.
    ClipboardImages(Result<Vec<ocean_agent_sdk::TurnImage>, String>),
    /// Enhanced-terminal Space press/release gesture. A tap remains a normal
    /// space; crossing the hold threshold activates one dictation generation.
    DictationHoldPressed,
    DictationHoldActivated {
        id: u64,
    },
    DictationHoldReleased,
    /// Explicit toggle fallback for terminals that cannot report key releases.
    DictationToggle,
    /// Local capture/transcription lifecycle. Generation ids make late device,
    /// HTTP, and transcript-insert completions harmless.
    DictationStart {
        id: u64,
        toggle: bool,
    },
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    DictationCaptureStarted {
        id: u64,
    },
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    DictationLevel {
        id: u64,
        level: f32,
    },
    DictationStop {
        id: u64,
    },
    DictationCaptured {
        id: u64,
        audio: Result<Vec<u8>, String>,
    },
    DictationTranscribed {
        id: u64,
        transcript: Result<String, String>,
    },
    DictationInsert {
        id: u64,
        text: String,
        /// When set, submit the inserted transcript through the Enter path.
        send: bool,
    },
    DictationCancel {
        id: u64,
    },
    /// Insert ordinary composer text through the component's UTF-8 cursor path.
    ComposerInsert(String),
    /// Open a file in the editor (from the file tree or the graph).
    OpenFile(PathBuf),
    /// Background Git status poll completed for a workspace generation.
    GitStatusLoaded {
        generation: u64,
        status: crate::shell::git::Status,
    },
    /// Session discovery for the startup resume picker completed.
    /// `workspace_root` and `include_all` discard a late result from an
    /// earlier root or show-all toggle; `title_epoch` reconciles titles
    /// confirmed after the scan started. `fell_back_global` is set when the
    /// list is recent sessions outside the current workspace.
    ResumeSessionsLoaded {
        workspace_root: String,
        include_all: bool,
        title_epoch: u64,
        fell_back_global: bool,
        /// Non-interactive sessions the default view omits; empty when
        /// show-all is on.
        hidden: crate::shell::sessions::HiddenCounts,
        sessions: Vec<crate::shell::sessions::Session>,
    },
    /// List the sessions of the left rail again.
    RefreshRailSessions,
    /// Session discovery for the left session rail completed.
    RailSessionsLoaded {
        generation: u64,
        title_epoch: u64,
        sessions: Vec<crate::shell::sessions::Session>,
    },
    /// Resume a session natively in the chat: load its transcript, bind future
    /// turns to `id`, and re-root the workbench to `cwd` (the dir the session
    /// ran in) so files/graph/turns follow the session.
    ResumeSession {
        id: AgentSessionId,
        cwd: PathBuf,
    },
    /// A global `/v1/events` envelope (permission requests/decisions ride here).
    OceanEvent(Box<ocean_core::EventEnvelope>),
    /// Successful `GET /v1/permissions` snapshot, scoped by App before rendering.
    PendingPermissions(Vec<ocean_core::PermissionStatus>),
    /// A pending permission was decided. The app replays the turn's decision
    /// token on the POST (OCEAN-185).
    PermissionDecided {
        permission_id: ocean_core::PermissionId,
        decision: ocean_core::PermissionDecision,
        /// The operator pressed a key on the card. False when skip-all decided.
        by_person: bool,
    },
    /// A question came up while nobody looked. See `app/alerts.rs`.
    CallSomebody {
        permission_id: ocean_core::PermissionId,
        call: ocean_cli::Call,
    },
    /// The operator answered a component card. App posts
    /// `/v1/component/event` and reports [`Action::ComponentAnswerResult`].
    ComponentAnswer {
        component_id: String,
        answer: ComponentAnswer,
    },
    /// `Ok` means the daemon accepted the component event. `Err` carries the
    /// failure string.
    ComponentAnswerResult {
        component_id: String,
        answer: ComponentAnswer,
        result: Result<(), String>,
    },
    /// `/board <room-key>` — open a persistent room's Kanban board projection
    /// in the center surface. `None` re-enters the last opened board.
    OpenBoard {
        room_key: Option<String>,
    },
    /// The daemon's board of a room. `generation` rejects A→B→A board switches;
    /// `last_seq` is where the app starts the room events SSE tail (strictly after).
    BoardHydrated {
        generation: u64,
        room_key: String,
        board: Box<ocean_board::Board>,
        last_seq: Option<u64>,
    },
    /// One live room message from the board's SSE tail. The component folds it
    /// into its board — the fold is order-independent.
    BoardRoomMessage {
        generation: u64,
        message: Box<ocean_core::RoomMessage>,
    },
    /// The messages of the board's room that the other members do not have yet, or
    /// will not get.
    BoardUnsent {
        generation: u64,
        items: Vec<ocean_core::RoomOutboxItem>,
    },
    /// Send a failed message again, or delete it for good.
    BoardSettleUnsent {
        client_event_id: String,
        settle: Settle,
    },
    /// The board's room SSE stream dropped. The client task reconnects from
    /// the last event id; the component shows a truthful "reconnecting" state
    /// until the next message or hydrate clears it.
    BoardStreamGap {
        generation: u64,
    },
    /// The board component committed an input-mode draft as an encoded card
    /// envelope body; the app posts it through the room message path.
    BoardPostCard {
        body: String,
    },
    /// A card-op POST completed. The card itself still arrives only via the
    /// SSE echo — `Ok` just releases the component's pending draft; `Err`
    /// carries the draft back so nothing typed is lost.
    BoardPostFinished {
        generation: u64,
        result: Result<(), String>,
    },
    /// Board hydrate failed (room missing, transport, decode). The app
    /// surfaces the error and stays off the board surface.
    BoardOpFailed {
        generation: u64,
        message: String,
    },
}
