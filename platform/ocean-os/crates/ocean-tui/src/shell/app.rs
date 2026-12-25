//! App — the terminal workbench frame:
//!
//! ```text
//! ┌ title row ──────────────────────────────────────────────┐
//! │ sessions │▏│ breadcrumb                 │▏│ work surface │
//! │ (left)   │ │ CENTER: chat/editor/graph  │ │ files/flow/  │
//! │          │ │ ────────────────────────── │ │ usage        │
//! │          │ │ terminal (docked bottom)   │ │              │
//! └ status row ──────────────────────────────────────────────┘
//! ```
//!
//! No tabs: sessions, the mutable right rail, and the terminal dock are
//! collapsible around one center working surface. Normal startup presents a
//! modal route chooser over a clean chat-only surface; explicit `--session`
//! bypasses it. The center swaps representations without changing the launch
//! workspace.
//!
//! Keys: ⌃⌥1 sessions · ⌃⌥2 files · ⌃⌥3 chat · ⌃⌥4 editor · ⌃⌥5 graph toggle ·
//! ⌃⌥6 terminal · Tab cycles focus · Esc → back to chat (double-Esc leaves the
//! terminal dock) · ⌃Q quits (⌃C passes to the PTY).

mod alerts;
pub(in crate::shell) mod card;
pub(in crate::shell) mod connect;
pub(in crate::shell) mod devices;
pub(in crate::shell) mod logout;
mod open_chat;
pub(in crate::shell) mod provider_wait;
pub(in crate::shell) mod rewind;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{
    Event as CrosstermEvent, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ocean_agent_sdk::{
    AgentSessionId, AgentTurnEvent, AgentTurnRequest, AgentTurnStatus, ThinkingLevel,
};
use ocean_core::{
    HandoffFile, PermissionDecision, PermissionId, PermissionMode, PermissionSettingsResponse,
    RequestId, SessionGoal, SessionGoalUpdate, UntrustedSkills,
};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use tokio::sync::mpsc;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use open_chat::Opening;

use super::{
    action::{Action, HealthSource, LoginTarget, Nav, SurfaceTarget},
    client::{DaemonClient, LocalState, ModelEntry, ModelPullStatus, SteerError, TurnSubmitError},
    component::Component,
    components::{
        board::BoardComponent,
        chat::{sanitize_line, ChatComponent, Story},
        editor::EditorComponent,
        file_tree::FileTreeComponent,
        flow::FlowComponent,
        graph::GraphComponent,
        pty_pane::PtyComponent,
        session_rail::SessionRailComponent,
        session_tray::{compact_tokens, SessionComponentTray, TokenUnits},
        session_usage::SessionUsageComponent,
        workflow_graph::WorkflowGraphComponent,
    },
    daemon_boot, dictation, envelope_matches_session, errfmt,
    event::{Event, EventHandler},
    git,
    herdr::Reporter as HerdrReporter,
    inspect::{self, spend, Answer, Topic},
    kitty, restart,
    resume::Reporter as ResumeReporter,
    running::{self, FlowPoll},
    status::{self, RecordingStatus, StatusData, Tone},
    theme::{self, g},
    tui,
};

const SESS_W: u16 = 30;
const TREE_W: u16 = 30;
const MIN_RAIL_W: u16 = 16;
const MIN_WORKSPACE_W: u16 = 40;
/// Default terminal-dock height; resizable at runtime (drag the splitter / ⌃⌥↑↓).
const TERM_H: u16 = 14;
/// How long an ephemeral notice occupies the bottom status row before the
/// tick path clears it — the idle row returns to its minimal, model-only set.
const STATUS_TTL: Duration = Duration::from_secs(8);
/// A quick Space tap remains typing; only a deliberate hold opens the mic.
const DICTATION_HOLD: Duration = Duration::from_millis(1000);
/// How often the Files tree is re-read and Git status re-polled.
const TREE_SCAN_EVERY: Duration = Duration::from_secs(1);
/// Clock-only repaint cadence while dictation owns the composer: its
/// `VOICE 00:01.2` timer counts tenths and the transcribing spinner turns
/// eight times a second. 10 fps, not the 30 Hz tick.
const SPINNER_REPAINT: Duration = Duration::from_millis(100);
/// Relative ages in the session rail, resume picker and editor header have
/// minute granularity. With nothing else changing, one repaint per half
/// minute keeps them honest without a per-surface registry.
const MINUTES_REPAINT: Duration = Duration::from_secs(30);
/// Floor for the dock and the main surface so neither can be squeezed to nothing.
const MIN_TERM_H: u16 = 3;
const MIN_CENTER_H: u16 = 5;
const MIN_TREE_WITH_TRAY_H: u16 = 5;
const MIN_TRAY_H: u16 = 6;

const PERMISSION_OPTIONS: [(PermissionMode, &str, &str); 3] = [
    (
        PermissionMode::Manual,
        "Manually approve",
        "Ocean pauses so you can approve each action.",
    ),
    (
        PermissionMode::Automatic,
        "Automatically approve",
        "Ocean runs on its own and pauses to ask if anything looks unsafe.",
    ),
    (
        PermissionMode::SkipAll,
        "Skip all approvals",
        "Even unsafe actions run; only calls that need a person pause.",
    ),
];

fn permission_mode_index(mode: PermissionMode) -> usize {
    PERMISSION_OPTIONS
        .iter()
        .position(|(candidate, _, _)| *candidate == mode)
        .unwrap_or(1)
}

fn permission_mode_label(mode: PermissionMode) -> &'static str {
    PERMISSION_OPTIONS[permission_mode_index(mode)].1
}

/// Status line for a turn that ended early; `None` for every other ending.
fn turn_stop_note(reason: Option<&str>) -> Option<&'static str> {
    match reason? {
        "repeat" => Some("stopped: kept repeating the same step"),
        "max_turns" => Some("stopped: reached the step limit"),
        _ => None,
    }
}

/// Largest dock height that still leaves the main surface `MIN_CENTER_H` rows,
/// given the center column's total height (crumb + surface + splitter + dock).
fn max_term_h(center_h: u16) -> u16 {
    // reserve: 1 crumb + 1 splitter + MIN_CENTER_H surface.
    center_h.saturating_sub(2 + MIN_CENTER_H).max(MIN_TERM_H)
}

/// Whether a clock-only repaint is due: `now` lies in a later `interval` slot
/// than the last painted frame, with slots counted from a fixed `origin`.
///
/// Phase-locking to a grid keeps the cadence exact under the 30 Hz tick.
/// Pacing by "at least `interval` since the last frame" would fire one tick
/// late every time (three 33.3 ms ticks are just short of 100 ms, and the draw
/// lands after the tick), turning 10 fps into 7.5 fps.
fn clock_boundary_crossed(
    origin: Instant,
    last_frame: Instant,
    now: Instant,
    interval: Duration,
) -> bool {
    let slot =
        |at: Instant| at.saturating_duration_since(origin).as_nanos() / interval.as_nanos().max(1);
    slot(now) > slot(last_frame)
}

/// Largest width one side rail may occupy while preserving the center and the
/// currently visible opposite rail. Each visible rail also owns a 1-cell
/// splitter; hidden rails consume no width regardless of their stored size.
fn max_rail_width(body_w: u16, opposite_w: Option<u16>) -> u16 {
    body_w
        .saturating_sub(MIN_WORKSPACE_W)
        .saturating_sub(1)
        .saturating_sub(opposite_w.map_or(0, |w| w.saturating_add(1)))
        .max(MIN_RAIL_W)
}

/// Split the visible Files rail into independent file-tree and session-component
/// panes. Tiny terminals and empty trays preserve the old full-height tree.
fn file_rail_rects(area: Rect, tray_visible: bool, desired_tray_h: u16) -> (Rect, Rect, Rect) {
    if !tray_visible || area.height < MIN_TREE_WITH_TRAY_H + 1 + MIN_TRAY_H || area.width == 0 {
        return (area, Rect::default(), Rect::default());
    }
    let tray_h = desired_tray_h
        .max(MIN_TRAY_H)
        .min(area.height - MIN_TREE_WITH_TRAY_H - 1);
    let tree_h = area.height - tray_h - 1;
    (
        Rect::new(area.x, area.y, area.width, tree_h),
        Rect::new(area.x, area.y + tree_h, area.width, 1),
        Rect::new(area.x, area.y + tree_h + 1, area.width, tray_h),
    )
}

/// What the center surface is showing (CTRL swaps editor↔graph the same way).
#[derive(Clone, Copy, PartialEq)]
enum Center {
    Chat,
    Editor,
    Graph,
    WorkflowGraph,
    Board,
}

fn visible_image_placements(
    center: Center,
    area: Rect,
    chat: &[kitty::Placement],
    editor: &[kitty::Placement],
) -> Vec<kitty::Placement> {
    if area.width == 0 || area.height == 0 {
        return Vec::new();
    }
    match center {
        Center::Chat => chat.to_vec(),
        Center::Editor => editor.to_vec(),
        Center::Graph | Center::WorkflowGraph | Center::Board => Vec::new(),
    }
}

/// The right rail is a mutable work-surface slot. Files is an explicit operator
/// destination; live projections may select Usage or Flow only while the
/// rail is hidden and auto-reveal remains permitted.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RightRailMode {
    Files,
    Usage,
    Flow,
}

/// Which visible pane has the keyboard.
#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Sessions,
    Tree,
    Center,
    Term,
}

#[derive(Clone, Copy, PartialEq)]
enum SelectionSpace {
    Screen,
    Chat,
    Editor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ProviderSection {
    Agent,
    /// Subscription CLIs that own their own login (Grok, Antigravity). Ocean
    /// only probes their sign-in state; there is no key to enter.
    Cli,
    Voice,
}

impl ProviderSection {
    fn label(self) -> &'static str {
        match self {
            Self::Agent => "AGENT MODELS",
            Self::Cli => "CLI LOGINS",
            Self::Voice => "VOICE MODELS",
        }
    }
}

/// One row in the `/providers` auth popup: a static descriptor (label, auth-file
/// block key, credential env vars) plus a status string computed at open time
/// and refreshed after an inline API-key save.
#[derive(Clone)]
struct ProviderRow {
    section: ProviderSection,
    label: &'static str,
    block_key: &'static str,
    env_vars: &'static [&'static str],
    status: String,
}

impl ProviderRow {
    /// OAuth providers (Claude Code, Codex) auth via a `type:"oauth"` block and
    /// a browser flow — every other row is a plain API key. Drives the Enter
    /// behavior in the popup (login vs inline key entry).
    fn is_oauth(&self) -> bool {
        matches!(
            self.block_key,
            "claude-code" | "openai-codex" | "openai-chatgpt"
        )
    }

    /// Subscription CLI rows (Grok, Antigravity): the CLI owns its login, so
    /// Enter can only point the user at the CLI's own `login` command.
    fn is_cli(&self) -> bool {
        self.section == ProviderSection::Cli
    }

    /// The command the user runs in a terminal to sign in, for CLI rows.
    fn cli_login_command(&self) -> Option<&'static str> {
        match self.block_key {
            "grok" => Some("grok login"),
            "antigravity" => Some("agy login"),
            _ => None,
        }
    }
}

/// Static descriptors (no per-open status) for [`ProviderRow`]. Voice uses
/// dedicated auth blocks so key saves cannot alter agent OAuth/model routing.
const PROVIDER_TABLE: &[(ProviderSection, &str, &str, &[&str])] = &[
    (ProviderSection::Agent, "Claude", "claude-code", &[]),
    (ProviderSection::Agent, "Codex", "openai-codex", &[]),
    (ProviderSection::Agent, "ChatGPT", "openai-chatgpt", &[]),
    (
        ProviderSection::Agent,
        "GLM",
        "glm",
        &[
            "ZAI_API_KEY",
            "GLM_API_KEY",
            "OCEAN_GLM_API_KEY",
            "ZHIPUAI_API_KEY",
            "BIGMODEL_API_KEY",
        ],
    ),
    (
        ProviderSection::Agent,
        "DeepSeek",
        "deepseek",
        &["DEEPSEEK_API_KEY", "OCEAN_DEEPSEEK_API_KEY"],
    ),
    (
        ProviderSection::Agent,
        "Kimi",
        "kimi-coding",
        &["KIMI_CODING_API_KEY", "OCEAN_KIMI_CODING_KEY"],
    ),
    (
        ProviderSection::Agent,
        "Moonshot",
        "kimi",
        &["MOONSHOT_API_KEY", "KIMI_API_KEY", "OCEAN_MOONSHOT_API_KEY"],
    ),
    (
        ProviderSection::Agent,
        "MiniMax",
        "minimax",
        &["MINIMAX_API_KEY", "OCEAN_MINIMAX_API_KEY"],
    ),
    (
        ProviderSection::Agent,
        "Gemini",
        "google",
        &["GEMINI_API_KEY", "GOOGLE_API_KEY", "OCEAN_GOOGLE_API_KEY"],
    ),
    (
        ProviderSection::Agent,
        "OpenAI",
        "openai",
        &["OPENAI_API_KEY", "OCEAN_OPENAI_API_KEY"],
    ),
    // Subscription CLIs: status comes from probing the CLI itself
    // (`grok models`, `agy login --status`), not from an auth-file block.
    // `XAI_API_KEY` is accepted by the Grok CLI route as an override.
    (ProviderSection::Cli, "Grok CLI", "grok", &["XAI_API_KEY"]),
    (ProviderSection::Cli, "Antigravity", "antigravity", &[]),
    (
        ProviderSection::Voice,
        "xAI Voice — STT / TTS",
        "xai",
        &["XAI_API_KEY"],
    ),
    (
        ProviderSection::Voice,
        "OpenAI Realtime — GPT Realtime",
        "openai-realtime",
        &["OCEAN_OPENAI_REALTIME_API_KEY", "OPENAI_REALTIME_API_KEY"],
    ),
];

/// `/providers` popup mode: list navigation, or inline API-key entry for the
/// selected API-key row.
#[derive(Clone)]
enum ProvidersMode {
    List,
    KeyEntry { block_key: String, buffer: String },
}

/// Render a probed subscription-CLI sign-in state as a `/providers` status.
fn native_cli_status_label(status: ocean_providers::NativeCliStatus) -> String {
    use ocean_providers::NativeCliStatus as S;
    match status {
        S::Ready => "cli signed in",
        S::Unauthenticated => "cli not signed in",
        S::OutOfCredit => "cli out of credit",
        S::NoAnswer => "cli gave no answer",
        S::Unavailable => "cli not installed",
    }
    .into()
}

/// Whether a `/providers` row status should render green: an env override, a
/// valid OAuth/API-key block, or a signed-in subscription CLI.
fn provider_status_is_ok(status: &str) -> bool {
    status.starts_with("env:") || matches!(status, "oauth ok" | "auth file" | "cli signed in")
}

/// Derive a `/providers` row status: env var (first hit) > auth-file block >
/// "not configured". OAuth blocks report
/// `oauth ok` / `oauth expired` based on the block's `expires` field; API-key
/// blocks report `auth file` when a non-empty key is present. Subscription CLI
/// rows (Grok, Antigravity) report the probed sign-in state of the CLI itself.
fn provider_status(
    block_key: &str,
    env_vars: &[&str],
    auth_json: &Option<serde_json::Value>,
) -> String {
    if let Some(var) = env_vars.iter().find(|v| {
        std::env::var(v)
            .ok()
            .filter(|x| !x.trim().is_empty())
            .is_some()
    }) {
        return format!("env:{var}");
    }
    let cli_provider = match block_key {
        "grok" => Some(ocean_providers::ProviderId::Grok),
        "antigravity" => Some(ocean_providers::ProviderId::Antigravity),
        _ => None,
    };
    if let Some(provider) = cli_provider {
        return native_cli_status_label(ocean_providers::native_cli_status(&provider));
    }
    let Some(json) = auth_json else {
        return "not configured".into();
    };
    let Some(entry) = json.pointer(&format!("/{block_key}")) else {
        return "not configured".into();
    };
    if matches!(block_key, "claude-code" | "openai-codex" | "openai-chatgpt") {
        let is_oauth = entry.pointer("/type").and_then(serde_json::Value::as_str) == Some("oauth");
        if !is_oauth {
            return "not configured".into();
        }
        let access = entry
            .pointer("/access")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty());
        if access.is_none() {
            return "not configured".into();
        }
        // `expires` is ms since epoch when large, seconds otherwise. Treat a
        // missing `expires` as "accept" (no expiry known), matching
        // ocean-providers' oauth_access_token.
        match entry
            .pointer("/expires")
            .and_then(serde_json::Value::as_i64)
        {
            Some(ms) => {
                let now_ms = unix_epoch_ms();
                let expires_ms = if ms >= 1_000_000_000_000 {
                    ms
                } else {
                    ms * 1000
                };
                if expires_ms <= now_ms {
                    "oauth expired".into()
                } else {
                    "oauth ok".into()
                }
            }
            None => "oauth ok".into(),
        }
    } else {
        let has_key = entry
            .pointer("/api_key")
            .or_else(|| entry.pointer("/key"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .is_some();
        if has_key {
            "auth file".into()
        } else {
            "not configured".into()
        }
    }
}

/// Current time in milliseconds since the Unix epoch (mirrors Ocean's auth-file
/// `expires` convention).
fn unix_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Status line for a finished `/goal` request. `result` is what the daemon now
/// stores, so finishing a goal that was never set says so.
fn goal_notice(
    update: Option<&SessionGoalUpdate>,
    result: &Result<Option<SessionGoal>, String>,
) -> String {
    match (update, result) {
        (_, Err(error)) => format!("/goal failed · {error}"),
        (Some(SessionGoalUpdate::Set { .. }), Ok(_)) => {
            "goal set · it steers every turn from your next message".into()
        }
        (Some(SessionGoalUpdate::Complete), Ok(Some(_))) => "goal marked done".into(),
        (Some(SessionGoalUpdate::Clear), Ok(_)) => "goal cleared".into(),
        (_, Ok(_)) => "no goal set · /goal <text> sets one".into(),
    }
}

/// The first message of a chat that continues from a handover. Its first line
/// becomes the title of the new session.
fn continue_from(handoff: &HandoffFile, note: &str) -> String {
    let title = handoff.title.trim_start_matches("Continue: ");
    let mut message = format!(
        "Continue: {title}\n\nThe handover is in `{}`.",
        handoff.path
    );
    if !handoff.outdated.is_empty() {
        message += " The files no longer bear out these statements in it:\n- ";
        message += &handoff.outdated.join("\n- ");
    }
    if !note.is_empty() {
        message += "\n\n";
        message += note;
    }
    message
}

/// The session-addressed URL a `/web` or `/desk` handoff opens. Both shapes
/// resolve to the exact same chat on the sibling surface: the desktop app
/// parses `ocean://session/<id>` (its Tauri shell registers the scheme and
/// forwards it to the UI, which switches sessions); the web PWA reads
/// `?session=<id>` at boot and binds it instead of the last persisted chat.
fn surface_handoff_url(target: SurfaceTarget, id: AgentSessionId) -> String {
    match target {
        SurfaceTarget::Web => format!("{}/?session={id}", surface_web_base()),
        SurfaceTarget::Desktop => format!("ocean://session/{id}"),
    }
}

/// Base URL of the ocean-surface web proxy for `/web`. Defaults to the
/// proxy's documented loopback port (`OCEAN_SURFACE_BIND` defaults to
/// `0.0.0.0:8790`).
fn surface_web_base() -> String {
    published_surface().unwrap_or_else(|| "http://127.0.0.1:8790".to_string())
}

/// `OCEAN_SURFACE_URL`: where the web proxy is served for other devices
/// (LAN/tailnet host, tunnel). Trailing slashes are trimmed so the query
/// joins cleanly.
fn published_surface() -> Option<String> {
    std::env::var("OCEAN_SURFACE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

struct SpaceHold {
    id: u64,
    pressed_at: Instant,
    started: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModelConfigTaskKind {
    Load,
    Save,
}

struct ModelConfigTask {
    session_id: AgentSessionId,
    generation: u64,
    kind: ModelConfigTaskKind,
    queue_pause_generation: Option<u64>,
    handle: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct SessionTitleSaveState {
    latest_generation: u64,
    in_flight_generation: Option<u64>,
    queued: Option<(u64, String)>,
    last_confirmed: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingModelPin {
    /// `None` only while the first session is still being created.
    session_id: Option<AgentSessionId>,
    model: String,
    /// Local selection generation. An event may independently retire this pin
    /// only while the task for this exact latest generation still owns it.
    generation: u64,
    queue_pause_generation: u64,
}

#[derive(Clone, Debug)]
struct PendingNewSession {
    generation: u64,
    session_id: Option<AgentSessionId>,
    binding_generation: u64,
    request_id: Option<RequestId>,
    cancel_attempts: u8,
    cancel_in_flight: bool,
    sync_in_flight: bool,
    sync_retry_count: u8,
    reconciliation_paused: bool,
    cwd: Option<PathBuf>,
    settled: bool,
}

const MAX_NEW_SESSION_CANCEL_ATTEMPTS: u8 = 3;

struct PendingInterruptSend {
    prompt: String,
    binding_generation: u64,
}

struct PendingPermissionSubmit {
    token: String,
    /// Where the turn runs, as its cards name it.
    folder: String,
    /// Each one is an [`Action::PermissionDecided`].
    decisions: HashMap<PermissionId, Action>,
}

/// A permission request still awaiting a daemon decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingPermission {
    request_id: RequestId,
    /// Skip-all never answers these: a person has to see the card.
    person_required: bool,
}

pub struct App {
    client: DaemonClient,
    project_commands_generation: u64,
    workspace_root: String,
    rail: SessionRailComponent,
    tree: FileTreeComponent,
    tray: SessionComponentTray,
    usage: SessionUsageComponent,
    chat: ChatComponent,
    pty: PtyComponent,
    editor: EditorComponent,
    graph: GraphComponent,
    workflow_graph: WorkflowGraphComponent,
    flow: FlowComponent,
    flow_poll: Arc<FlowPoll>,
    board: BoardComponent,
    /// Monotonic identity for the current board view. Re-opening a board (or
    /// switching rooms) invalidates queued hydrate/stream completions from the
    /// superseded board — the same A→B→A guard the session binding uses.
    board_generation: u64,
    /// The board's room events SSE tail; aborted on board switch.
    board_stream_task: Option<tokio::task::JoinHandle<()>>,
    /// Last successfully opened board room — bare `/board` re-enters it.
    last_board_room: Option<String>,
    right_rail_mode: RightRailMode,
    center: Center,
    focus: Focus,
    session_id: Option<AgentSessionId>,
    /// Request id from the bound session's latest authoritative `TurnStarted`
    /// or accepted turn acknowledgement; the daemon defines the agent turn id
    /// as this cancellable request id.
    active_request_id: Option<RequestId>,
    /// Esc may land before either acknowledgement path exposes the request id.
    /// Keep that stop intent armed and fire it the instant the id arrives.
    interrupt_pending: bool,
    pending_interrupt_send: Option<PendingInterruptSend>,
    /// Monotonic identity for the current session binding. A→B→A rebinding
    /// cannot make an old completion current merely because the UUID matches.
    session_binding_generation: u64,
    /// Monotonic identity for the current scoped SSE task. Replacing history
    /// from a sync fence invalidates envelopes already queued by the old task.
    stream_generation: u64,
    /// Monotonic identity for best-effort resume/busy activity probes. New
    /// submissions and compact operations invalidate older probe completions.
    session_activity_probe_generation: u64,
    /// A `/new` requested during a turn owns the old binding until its exact
    /// request finishes or a fenced sync proves the session idle.
    pending_new_session: Option<PendingNewSession>,
    new_session_generation: u64,
    /// Best-effort projection of the authoritative TUI lifecycle into a
    /// surrounding Herdr pane. Disabled automatically outside Herdr.
    herdr: HerdrReporter,
    /// Program Resume Protocol (OSC 7577) reporter for Rex and other
    /// OSC 7577–capable terminals. Disabled automatically when `OSC7577_TOKEN`
    /// is absent or during unit tests.
    resume: ResumeReporter,
    /// Model selected for the current or next session. For a bound session this
    /// mirrors the daemon's persisted session-config value, not a UI-only guess.
    model_override: Option<String>,
    /// Invalidates late session-model GET/PATCH completions across rapid model
    /// picks and A→B→A session switches.
    model_config_generation: u64,
    /// Latest monotonic daemon authority accepted for the bound session.
    model_config_revision: Option<u64>,
    /// Daemon-owned model at `model_config_revision`. While a newer local pin is
    /// pending, `model_override` may remain optimistic but this value still
    /// records external authority for response-order adjudication.
    authoritative_model: Option<String>,
    /// Latest session model read/save. Same-session saves serialize so an older
    /// already-admitted PATCH cannot commit after a newer selection.
    model_config_task: Option<ModelConfigTask>,
    /// Monotonic local rename generation fencing delayed `/rename` completions.
    session_title_generation: u64,
    /// Per-session serialized rename queue so rapid `/rename` commands and
    /// A→B→A switches never race or let an older rename overwrite a newer one.
    session_title_saves: HashMap<AgentSessionId, SessionTitleSaveState>,
    /// Monotonic epoch advanced whenever a daemon-confirmed title is applied,
    /// reconciling in-flight discovery scans started before that confirmation.
    session_title_epoch: u64,
    confirmed_session_titles: HashMap<String, (u64, String)>,
    /// One `/goal` request at a time, so two changes cannot land out of order.
    goal_in_flight: bool,
    handoff_in_flight: bool,
    rail_dirty: bool,
    rail_loading: bool,
    rail_refresh_generation: u64,
    /// Local selection awaiting durable session authority. Revisioned events
    /// remain observable while this optimistic selection is pending; the PATCH
    /// response/event revision decides which authority is newest.
    pending_model_pin: Option<PendingModelPin>,
    /// The live SSE subscription for `session_id`. Held so a session switch
    /// aborts the superseded stream instead of leaking it (a leaked stream
    /// kept pumping a stale session's events into the chat).
    stream_task: Option<tokio::task::JoinHandle<()>>,
    /// The health-monitor task that re-probes and triggers autostart on failure.
    health_task: Option<tokio::task::JoinHandle<()>>,
    /// Ephemeral notice/error message (unresolved error/notice bucket). Typed
    /// health lives in `health`; this never carries connection state. Written
    /// via `set_notice` and expired back to empty on the tick path
    /// (`STATUS_TTL`) so a stale acknowledgement can't squat on the idle row.
    status: String,
    /// When `status` was last written — drives `expire_status`.
    status_at: Instant,
    /// Typed per-source health (daemon probe · SSE transport) — degraded
    /// conditions render in the bottom row; recovery renders nothing.
    health: status::Health,
    installed_update_notice: Option<String>,
    /// True while a `/login` OAuth flow is running off-thread. A second
    /// `/login` while set is rejected with a busy status instead of racing a
    /// second callback server / browser launch.
    login_in_flight: bool,
    /// Session whose compact request is in flight, or whose committed outcome
    /// could not be refreshed. New turns for this session are rejected so the
    /// local transcript cannot race or lie about the daemon's replacement.
    compacting_session: Option<AgentSessionId>,
    opening: Opening,
    /// The request is no longer in flight, but the matching authoritative
    /// transcript still must be reloaded before that session may submit.
    compact_refresh_required: bool,
    /// True only while the POST compact future owns the current operation.
    /// Its own lease-scoped invalidations defer until the response arrives.
    compact_request_in_flight: bool,
    /// A replay reset or session-changed event arrived while compact held the
    /// daemon lease; follow the compact response with refresh-only sync.
    compact_invalidation_pending: bool,
    /// What the hooks have to say about the summary, a line each. The chat shows it
    /// once no further sync replaces what is there.
    compact_notices: String,
    /// Binding generation captured by the active compact/sync operation.
    compact_binding_generation: u64,
    /// Monotonic identity for compact/sync completions within one binding.
    compact_operation_generation: u64,
    /// Sessions whose compact/sync outcome is not yet installed locally. This
    /// survives A→B→A rebinding; returning to one forces refresh-only sync.
    sessions_requiring_sync: HashSet<AgentSessionId>,
    /// Sessions whose turn POST connected but lost its acknowledgement. This is
    /// session-scoped durable UI uncertainty: it survives A→B→A rebinding and
    /// blocks new submissions until a fenced sync or TurnFinished resolves it.
    sessions_with_unknown_turn_outcome: HashSet<AgentSessionId>,
    should_quit: bool,
    /// Idle `/restart`. `App::run` does the blocking work, then stores a plan
    /// and leaves the loop. `should_quit` stays false so OSC 7577 is kept.
    restart_requested: bool,
    restart_plan: Option<RestartPlan>,
    actions_tx: mpsc::UnboundedSender<Action>,
    actions_rx: mpsc::UnboundedReceiver<Action>,
    /// Hold-Space is enabled only when the terminal reports real key releases.
    hold_to_dictate: bool,
    /// Finished-transcript submit policy from `OCEAN_VOICE_SEND`.
    voice_send: dictation::VoiceSend,
    space_hold: Option<SpaceHold>,
    next_dictation_id: u64,
    active_dictation_id: Option<u64>,
    dictation_capture: Option<(u64, dictation::CaptureHandle)>,
    dictation_task: Option<tokio::task::JoinHandle<()>>,
    /// OCEAN-185: the token and early decisions awaiting request correlation.
    pending_permission_submit: Option<PendingPermissionSubmit>,
    decision_tokens: HashMap<RequestId, String>,
    pending_permissions: HashMap<PermissionId, PendingPermission>,
    alerts: alerts::Alerts,
    /// Requests that were already active when this TUI received a daemon-
    /// confirmed effective skip-all save. Only these request ids may bridge
    /// later same-turn prompts; never use a stale global cache to approve a new
    /// turn after another client or daemon restart changes the policy.
    skip_all_requests: HashSet<RequestId>,
    /// Pane rects from the last draw, for mouse routing.
    r_body: Rect,
    r_sessions: Rect,
    r_tree: Rect,
    r_tray: Rect,
    r_center: Rect,
    r_term: Rect,
    /// The full center COLUMN (crumb + surface + splitter + dock), for clamping
    /// a terminal-dock resize against the available height.
    r_center_col: Rect,
    r_split_term: Rect,
    r_split_tray: Rect,
    /// Vertical rail splitters and their operator-controlled widths.
    r_split_sessions: Rect,
    r_split_tree: Rect,
    sessions_w: u16,
    tree_w: u16,
    dragging_sessions: bool,
    dragging_tree: bool,
    /// Terminal dock height in rows — resizable (drag the splitter or ⌃⌥↑/↓).
    term_h: u16,
    /// True while the operator is dragging the horizontal dock splitter.
    dragging_term: bool,
    /// `/models` picker overlay. `models_entries` is fetched fresh from the
    /// daemon on open (ready models first, registry order within); `models_sel`
    /// indexes into it; `models_hit` maps drawn rows back to entries for mouse
    /// clicks; `thinking_override` rides every subsequent turn as the per-turn
    /// `thinking_level` (None = daemon default).
    models_open: bool,
    models_loading: bool,
    models_load_confirm: Option<(String, String)>,
    models_load_notice: Option<String>,
    // A missing deadline means the POST is still awaiting acknowledgement.
    models_preloads: HashMap<String, Option<Instant>>,
    models_next_poll: Instant,
    models_polling: bool,
    models_picker: Vec<ModelEntry>,
    models_routes: Vec<ModelEntry>,
    models_show_all: bool,
    models_entries: Vec<ModelEntry>,
    models_pull_peers: Option<Vec<String>>,
    models_pull_form: Option<ModelPullForm>,
    models_pull_running: bool,
    /// The download that runs, once the daemon has named it.
    models_pull_job: Option<uuid::Uuid>,
    models_pull_text: Option<String>,
    models_current: String,
    models_sel: usize,
    models_hit: Vec<(Rect, usize)>,
    thinking_override: Option<ThinkingLevel>,
    /// Picker-local effort choice. `Some(None)` means the user staged the
    /// daemon default; `None` means the picker is closed/not initialized.
    /// Cycling must not change the active per-turn override until apply.
    models_thinking_override: Option<Option<ThinkingLevel>>,
    /// `/advisor` picker overlay — the per-session second-opinion reviewer.
    /// Reuses `models_picker` (the same registry fetch) for its model list,
    /// with an "off" row on top. `advisor_ctl` rides every turn as the per-turn
    /// advisor override (None = defer to the daemon's global `[roles].advisor`).
    /// `advisor_hit` maps drawn rows back to a pick (0 = off, i+1 = entry i).
    advisor_open: bool,
    advisor_sel: usize,
    advisor_hit: Vec<(Rect, usize)>,
    advisor_ctl: Option<ocean_agent_sdk::AdvisorControl>,
    /// `/memory` browser overlay: fetched entries, a client-side search filter
    /// (typed into the overlay), the selection cursor, and hit-testing rects.
    memory_open: bool,
    rewind: Option<rewind::Rewind>,
    connect: Option<connect::Connect>,
    devices: Option<devices::DevicesView>,
    logout: Option<logout::LogoutView>,
    memory_loading: bool,
    memory_entries: Vec<crate::shell::client::MemoryEntry>,
    memory_query: String,
    memory_sel: usize,
    /// The panel of `inspect.rs`, when open.
    inspect: Option<inspect::Panel>,
    inspect_request: u64,
    /// `/image` full-screen viewer: `Some(abs_path)` when open. `image_body` is
    /// the cell rect the pixels fill (set during draw); `image_placed` tracks
    /// whether the kitty image is currently on screen (place once, clear on
    /// close — see the post-draw emission in `run`).
    image_view: Option<PathBuf>,
    image_body: Rect,
    image_placed: bool,
    /// Inline image placements from the last frame's chat + editor. Diffed
    /// after every Ratatui draw so static images aren't retransmitted.
    previous_placements: Vec<kitty::Placement>,
    /// True when the image viewer was open in the previous frame — used to
    /// trigger one CLEAR_ALL when it closes.
    image_view_was_open: bool,
    /// Mouse text selection. Chat and editor selections use stable content rows;
    /// other panes use terminal screen rows. `sel_rect` keeps the sweep bounded
    /// to the pane where it began. Releasing auto-copies the swept text.
    sel_press: Option<(u16, usize)>,
    sel_rect: Option<Rect>,
    selection: Option<((u16, usize), (u16, usize))>,
    /// Stable content rows encountered while a chat/editor selection is live.
    selection_rows: BTreeMap<usize, Vec<String>>,
    selection_space: SelectionSpace,
    /// Cell symbols of the last drawn frame (row-major), captured only while a
    /// selection is live, so release-time copy reads exactly what was shown.
    frame_cells: Vec<Vec<String>>,
    /// Images captured from the system clipboard and queued for the next turn.
    pending_images: Vec<ocean_agent_sdk::TurnImage>,
    /// Submitted images retained only until the daemon accepts or definitely
    /// rejects the turn, so definitely-unsent failures can restore attachments.
    in_flight_images: Vec<ocean_agent_sdk::TurnImage>,
    /// Panel visibility (CTRL's collapsible rails + terminal dock).
    show_sessions: bool,
    show_tree: bool,
    /// Set by an explicit operator close. Session-component lifecycle updates
    /// may auto-reveal Files only while this latch is clear; explicit reopen
    /// paths clear it again.
    tree_auto_reveal_suppressed: bool,
    show_term: bool,
    /// Title-bar buttons: (hit rect, button), rebuilt on every title draw —
    /// mouse-first navigation, restored per operator request.
    buttons: Vec<(Rect, Btn)>,
    /// Double-Esc latch for the terminal dock: a single Esc belongs to the
    /// shell, so leaving the dock by keyboard takes two. Armed on the first Esc
    /// while focus is Term, disarmed on any other key or when focus leaves Term.
    esc_armed: bool,
    /// Last time the file tree was re-read from disk (throttles the live rescan).
    last_tree_scan: Instant,
    /// When the last frame was painted; clock-only repaints are paced from it.
    last_frame_at: Instant,
    /// Fixed origin for the clock-only repaint grid (`clock_boundary_crossed`).
    clock_origin: Instant,
    /// Cached git status of the active workspace for the status-line dashboard.
    /// Refreshed in the background at startup and on the throttled tree tick.
    git_status: git::Status,
    git_status_in_flight: bool,
    git_status_generation: u64,
    /// `/settings` overlay: open flag + selected row.
    settings_open: bool,
    settings_sel: usize,
    /// `/permissions` daemon-owned approval picker.
    permissions_open: bool,
    permissions_loading: bool,
    permissions_saving: bool,
    permissions_sel: usize,
    permissions_persisted: Option<PermissionMode>,
    permissions_effective: Option<PermissionMode>,
    permissions_env_override: Option<PermissionMode>,
    permissions_hit: Vec<(Rect, usize)>,
    /// `/providers` popup: auth-status list + inline API-key entry.
    providers_open: bool,
    providers_sel: usize,
    providers_rows: Vec<ProviderRow>,
    providers_mode: ProvidersMode,
    /// Startup chooser; the clean chat surface stays behind it until a route is selected.
    launch_open: bool,
    launch_sel: usize,
    launch_hit: Vec<(Rect, usize)>,
    /// Flat session list opened from the launch chooser.
    resume_open: bool,
    resume_loading: bool,
    /// `include_all` of the discovery request currently in flight.
    resume_inflight_include_all: bool,
    /// When false, discovery keeps interactive clients only.
    resume_show_all: bool,
    /// Last applied discovery searched outside this workspace.
    resume_fallback_global: bool,
    /// Hidden non-interactive counts from the last default-view discovery.
    resume_hidden: crate::shell::sessions::HiddenCounts,
    resume_sel: usize,
    /// Type-to-filter query. Empty matches every loaded session.
    resume_query: String,
    resume_sessions: Vec<crate::shell::sessions::Session>,
    resume_hit: Vec<(Rect, usize)>,
}

/// Bound chat a clean exit may offer to reopen.
///
/// [`App::run`] returns this only when the loop finishes without error. A
/// panic never produces it, and a draw or startup failure returns `Err`, so
/// neither path can print a resume command for a chat that did not exit cleanly.
pub(crate) struct CleanExit {
    pub(crate) session_id: Option<AgentSessionId>,
    pub(crate) daemon_url: String,
}

/// How [`App::run`] left the event loop.
pub(crate) enum RunOutcome {
    /// Operator quit, or the terminal closed. OSC 7577 is cleared only when
    /// `should_quit` was set (`Ctrl-Q` or `/quit`).
    Exited(CleanExit),
    /// Re-exec the installed `ocean` after the terminal guard drops.
    Restart(RestartPlan),
}

/// Installed launcher, resume argv, and workspace cwd for `/restart`.
pub(crate) struct RestartPlan {
    pub(crate) binary: PathBuf,
    pub(crate) argv: Vec<String>,
    /// Workspace root. Not canonicalized, and not `current_exe`.
    pub(crate) cwd: String,
}

fn restart_failure_label(outcome: &daemon_boot::RestartDaemonOutcome) -> String {
    match outcome {
        daemon_boot::RestartDaemonOutcome::AlreadyCurrent => "daemon already current".into(),
        daemon_boot::RestartDaemonOutcome::Started => "daemon restarted".into(),
        daemon_boot::RestartDaemonOutcome::SupervisionUnknown => "supervision unknown".into(),
        daemon_boot::RestartDaemonOutcome::SupervisionMaintenance => "launchd maintenance".into(),
        daemon_boot::RestartDaemonOutcome::BinaryNotFound => "daemon binary not found".into(),
        daemon_boot::RestartDaemonOutcome::Failed(error) => format!("restart failed: {error}"),
    }
}

/// A title-bar button — the clickable icon toggles on the right of the title
/// row. Buttons TOGGLE (rails/terminal) or select the center surface; keys
/// and `/` commands mirror them but always-show instead of toggling.
#[derive(Clone, Copy, PartialEq)]
enum Btn {
    Sessions,
    Chat,
    Editor,
    Graph,
    Term,
    Tree,
}

impl App {
    pub fn new(client: DaemonClient, workspace_root: String) -> Self {
        let (actions_tx, actions_rx) = mpsc::unbounded_channel();
        let root = PathBuf::from(&workspace_root);
        let resume = ResumeReporter::from_env(client.base_url());
        let mut app = Self {
            project_commands_generation: 0,
            client,
            workspace_root,
            rail: SessionRailComponent::new(root.clone()),
            tree: FileTreeComponent::new(root.clone()),
            tray: SessionComponentTray::new(),
            usage: SessionUsageComponent::default(),
            chat: ChatComponent::new(),
            pty: PtyComponent::default(),
            editor: EditorComponent::new(root.clone()),
            graph: GraphComponent::new(root),
            workflow_graph: WorkflowGraphComponent::default(),
            flow: FlowComponent::default(),
            flow_poll: Arc::default(),
            board: BoardComponent::default(),
            board_generation: 0,
            board_stream_task: None,
            last_board_room: None,
            right_rail_mode: RightRailMode::Files,
            // Land in the chat, typing-ready — the rail is one click away.
            center: Center::Chat,
            focus: Focus::Center,
            session_id: None,
            active_request_id: None,
            interrupt_pending: false,
            pending_interrupt_send: None,
            session_binding_generation: 0,
            stream_generation: 0,
            session_activity_probe_generation: 0,
            pending_new_session: None,
            new_session_generation: 0,
            herdr: HerdrReporter::from_env(),
            resume,
            model_override: None,
            model_config_generation: 0,
            model_config_revision: None,
            authoritative_model: None,
            model_config_task: None,
            session_title_generation: 0,
            session_title_saves: HashMap::new(),
            session_title_epoch: 0,
            confirmed_session_titles: HashMap::new(),
            goal_in_flight: false,
            handoff_in_flight: false,
            rail_dirty: false,
            rail_loading: false,
            rail_refresh_generation: 0,
            pending_model_pin: None,
            stream_task: None,
            health_task: None,
            status: String::new(),
            status_at: Instant::now(),
            health: status::Health::default(),
            installed_update_notice: None,
            login_in_flight: false,
            compacting_session: None,
            opening: Opening::default(),
            compact_refresh_required: false,
            compact_request_in_flight: false,
            compact_invalidation_pending: false,
            compact_notices: String::new(),
            compact_binding_generation: 0,
            compact_operation_generation: 0,
            sessions_requiring_sync: HashSet::new(),
            sessions_with_unknown_turn_outcome: HashSet::new(),
            should_quit: false,
            restart_requested: false,
            restart_plan: None,
            actions_tx,
            actions_rx,
            hold_to_dictate: false,
            voice_send: dictation::VoiceSend::from_env(),
            space_hold: None,
            next_dictation_id: 0,
            active_dictation_id: None,
            dictation_capture: None,
            dictation_task: None,
            pending_permission_submit: None,
            decision_tokens: HashMap::new(),
            pending_permissions: HashMap::new(),
            alerts: alerts::Alerts::new(super::client::config_dir()),
            skip_all_requests: HashSet::new(),
            r_body: Rect::default(),
            r_sessions: Rect::default(),
            r_tree: Rect::default(),
            r_tray: Rect::default(),
            r_center: Rect::default(),
            r_term: Rect::default(),
            r_center_col: Rect::default(),
            r_split_term: Rect::default(),
            r_split_tray: Rect::default(),
            r_split_sessions: Rect::default(),
            r_split_tree: Rect::default(),
            sessions_w: SESS_W,
            tree_w: TREE_W,
            dragging_sessions: false,
            dragging_tree: false,
            term_h: TERM_H,
            dragging_term: false,
            models_open: false,
            models_loading: false,
            models_load_confirm: None,
            models_load_notice: None,
            models_preloads: HashMap::new(),
            models_next_poll: Instant::now(),
            models_polling: false,
            models_picker: Vec::new(),
            models_routes: Vec::new(),
            models_show_all: false,
            models_entries: Vec::new(),
            models_pull_peers: None,
            models_pull_form: None,
            models_pull_running: false,
            models_pull_job: None,
            models_pull_text: None,
            models_current: String::new(),
            models_sel: 0,
            models_hit: Vec::new(),
            thinking_override: None,
            models_thinking_override: None,
            advisor_open: false,
            advisor_sel: 0,
            advisor_hit: Vec::new(),
            advisor_ctl: None,
            memory_open: false,
            rewind: None,
            connect: None,
            devices: None,
            logout: None,
            memory_loading: false,
            memory_entries: Vec::new(),
            memory_query: String::new(),
            memory_sel: 0,
            inspect: None,
            inspect_request: 0,
            image_view: None,
            image_body: Rect::default(),
            image_placed: false,
            previous_placements: Vec::new(),
            image_view_was_open: false,
            sel_press: None,
            sel_rect: None,
            selection: None,
            selection_rows: BTreeMap::new(),
            selection_space: SelectionSpace::Screen,
            frame_cells: Vec::new(),
            pending_images: Vec::new(),
            in_flight_images: Vec::new(),
            show_sessions: false,
            show_tree: false,
            tree_auto_reveal_suppressed: false,
            show_term: false,
            buttons: Vec::new(),
            esc_armed: false,
            last_tree_scan: Instant::now(),
            last_frame_at: Instant::now(),
            clock_origin: Instant::now(),
            git_status: git::Status::default(),
            git_status_in_flight: false,
            git_status_generation: 0,
            settings_open: false,
            settings_sel: 0,
            permissions_open: false,
            permissions_loading: false,
            permissions_saving: false,
            permissions_sel: permission_mode_index(PermissionMode::Automatic),
            permissions_persisted: None,
            permissions_effective: None,
            permissions_env_override: None,
            permissions_hit: Vec::new(),
            providers_open: false,
            providers_sel: 0,
            providers_rows: Vec::new(),
            providers_mode: ProvidersMode::List,
            launch_open: true,
            launch_sel: 0,
            launch_hit: Vec::new(),
            resume_open: false,
            resume_loading: false,
            resume_inflight_include_all: false,
            resume_show_all: false,
            resume_fallback_global: false,
            resume_hidden: Default::default(),
            resume_sel: 0,
            resume_query: String::new(),
            resume_sessions: Vec::new(),
            resume_hit: Vec::new(),
        };
        app.apply_focus();
        // `@` file mentions index the launch project from the start.
        app.chat
            .set_mention_root(PathBuf::from(&app.workspace_root));
        // Welcome empty-state: tell the chat whether providers are configured.
        app.refresh_welcome_provider_line();
        // A normal launch starts clean. Explicit `--session` remains a direct
        // opt-in handled by `resume_initial_session`.
        // Inject visual-harness components when OCEAN_TUI_COMPONENT_DEMO is set.
        app.chat.maybe_inject_demo();
        app
    }

    pub fn set_hold_to_dictate(&mut self, supported: bool) {
        self.hold_to_dictate = supported;
    }

    /// Apply an explicit `--session` selection after normal construction. The
    /// launch workspace remains authoritative for future turns; only transcript
    /// history and the scoped event stream switch to the requested session.
    pub fn resume_initial_session(
        &mut self,
        session: crate::shell::sessions::Session,
    ) -> anyhow::Result<()> {
        let id = AgentSessionId(uuid::Uuid::parse_str(&session.id)?);
        self.show_session(id);
        if self.compacting_session != Some(id) && !self.sessions_requiring_sync.contains(&id) {
            self.spawn_session_activity_probe(id, self.session_binding_generation, 0, false, false);
        }
        // This initialization path intentionally skips dispatch (replay_first
        // differs from a fresh mint), so explicitly deliver the same bind
        // action to session-scoped components. Use ResumeSession so the
        // `--session` startup path reports the correct `resume` source to Herdr.
        let resume = Action::ResumeSession {
            id,
            cwd: session.cwd,
        };
        let _ = self.tray.update(&resume);
        self.herdr.observe(&resume, self.session_id);
        self.sync_resume();
        self.rail.live_id = Some(session.id);
        self.launch_open = false;
        Ok(())
    }

    /// Somebody looked at this chat, so its failure needs nobody any more.
    fn see_chat(&self, id: AgentSessionId) {
        let (client, poll) = (self.client.clone(), self.flow_poll.clone());
        tokio::spawn(async move { client.see_chat(id, &poll).await });
    }

    fn sync_resume(&mut self) {
        self.resume.sync(self.session_id, &self.workspace_root);
    }

    pub async fn run(mut self, terminal: &mut tui::Tui) -> anyhow::Result<RunOutcome> {
        self.sync_resume();
        self.request_git_status();
        // One-shot startup fetch of the model registry so the status row can
        // show the daemon's current model BEFORE the first turn (chat.model()
        // is None until TurnStarted; the picker fetch only runs on `/models`).
        // Lives here, not App::new: construction stays pure and runtime-free.
        {
            let client = self.client.clone();
            let tx = self.actions_tx.clone();
            tokio::spawn(async move {
                if let Ok(r) = client.models().await {
                    let _ = tx.send(Action::ModelsLoaded(r));
                }
            });
        }
        let mut events = EventHandler::new(30.0, 60.0);

        {
            let client = self.client.clone();
            let tx = self.actions_tx.clone();
            let base_url = client.base_url().to_string();
            let guard = Arc::new(daemon_boot::AutostartGuard::new());

            self.health_task = Some(tokio::spawn(async move {
                use super::installed_update::{CheckSchedule, RunningBuild};

                let mut healthy = false;
                let running = tokio::task::spawn_blocking(RunningBuild::detect)
                    .await
                    .ok()
                    .flatten()
                    .map(Arc::new);
                let mut update_schedule = CheckSchedule::default();
                let mut last_notice = None;
                // Short initial delay so the splash can render before the
                // first probe runs.
                tokio::time::sleep(Duration::from_millis(500)).await;
                loop {
                    let probe = tokio::time::timeout(Duration::from_secs(3), client.health()).await;
                    if let Some(running) = running
                        .as_ref()
                        .filter(|_| update_schedule.due(Instant::now()))
                    {
                        let running = Arc::clone(running);
                        let daemon = probe.as_ref().ok().and_then(|result| result.as_ref().ok());
                        let daemon = daemon.cloned();
                        let notice =
                            tokio::task::spawn_blocking(move || running.notice(daemon.as_ref()))
                                .await;
                        if let Some(notice) = notice.ok().filter(|notice| *notice != last_notice) {
                            last_notice.clone_from(&notice);
                            let _ = tx.send(Action::InstalledUpdateNotice(notice));
                        }
                    }
                    match probe {
                        Ok(Ok(_)) => {
                            if !healthy {
                                // Typed recovery: clears ONLY the daemon source;
                                // no connected success text is rendered.
                                let _ = tx.send(Action::HealthRecovered(HealthSource::Daemon));
                                healthy = true;
                            }
                            tokio::time::sleep(Duration::from_secs(15)).await;
                        }
                        failure => {
                            if healthy {
                                healthy = false;
                            }
                            let outcome = if daemon_boot::health_probe_allows_autostart(&failure) {
                                let base_url2 = base_url.clone();
                                let guard2 = Arc::clone(&guard);
                                tokio::task::spawn_blocking(move || {
                                    daemon_boot::maybe_autostart_prod(&base_url2, &guard2)
                                })
                                .await
                                .unwrap_or(
                                    daemon_boot::AutostartOutcome::SpawnFailed(
                                        "autostart task panicked".into(),
                                    ),
                                )
                            } else {
                                // Timeout, HTTP and decode failures describe a
                                // degraded daemon, not an absent one.
                                daemon_boot::AutostartOutcome::NotEligible
                            };
                            // Typed degradation: the condition persists on the
                            // daemon source until ITS probe recovers — notices
                            // and SSE transitions can no longer overwrite it.
                            let condition = match outcome {
                                daemon_boot::AutostartOutcome::Started => {
                                    Some("daemon starting".to_string())
                                }
                                daemon_boot::AutostartOutcome::BinaryNotFound => {
                                    Some("daemon binary not found".to_string())
                                }
                                daemon_boot::AutostartOutcome::SpawnFailed(_) => {
                                    Some("daemon autostart failed".to_string())
                                }
                                daemon_boot::AutostartOutcome::NotEligible => Some(format!(
                                    "daemon offline at {}",
                                    daemon_boot::host_port(&base_url)
                                )),
                                // Don't spam a fresh condition on every probe.
                                daemon_boot::AutostartOutcome::RateLimited => None,
                                daemon_boot::AutostartOutcome::SupervisionUnknown => {
                                    Some("daemon autostart blocked".to_string())
                                }
                                // Installer maintenance window: launchd's
                                // RunAtLoad brings the daemon back on its own;
                                // spawning here would orphan-race the port.
                                daemon_boot::AutostartOutcome::SupervisionMaintenance => {
                                    Some("daemon restarting under launchd maintenance".to_string())
                                }
                            };
                            if let Some(condition) = condition {
                                let _ = tx.send(Action::HealthDegraded {
                                    source: HealthSource::Daemon,
                                    condition,
                                });
                            }
                            tokio::time::sleep(Duration::from_secs(3)).await;
                        }
                    }
                }
            }));

            // Global /v1/events: permission requests/decisions live here.
            self.client
                .spawn_global_event_stream(self.actions_tx.clone());
            self.client
                .spawn_observatory_stream(self.actions_tx.clone());
            running::spawn_poll(
                self.client.clone(),
                self.flow_poll.clone(),
                self.actions_tx.clone(),
            );
        }

        // Render-on-demand: draw INSTANTLY in response to input (buttery scroll/
        // typing), coalesce async/streaming redraws onto the render tick, and do
        // NOT repaint when nothing changed. The old loop drew the whole workbench
        // unconditionally at render_hz and never on input, so a keypress waited a
        // frame and, if a draw ran long, input backed up behind the timer.
        let mut dirty = true; // paint the first frame
        while !self.should_quit && self.restart_plan.is_none() {
            let Some(event) = events.next().await else {
                break;
            };
            let is_render = matches!(event, Event::Render);
            let mut immediate = false;
            match event {
                Event::Render => {}
                Event::Tick => {
                    if self.on_tick(Instant::now(), chrono::Utc::now()) {
                        dirty = true;
                    }
                }
                Event::Crossterm(evt) => {
                    self.on_input(evt);
                    immediate = true; // paint this frame now — no timer wait
                }
            }
            while let Ok(action) = self.actions_rx.try_recv() {
                if self.action_repaints(&action) {
                    dirty = true;
                }
                self.dispatch(action);
            }
            if let Some(call) = self.alerts.take() {
                kitty::emit(&call);
            }
            // Close / switch the full-screen image viewer: clear its pixels and
            // force a repaint so the workbench comes back clean.
            if self.image_placed && self.image_view.is_none() {
                kitty::clear_all();
                self.image_placed = false;
                self.previous_placements.clear();
                let _ = terminal.clear();
                dirty = true;
            }
            // Any modal overlay open clears inline images so they don't bleed
            // through. Same for the image viewer itself (it owns the layer).
            let overlay_open = self.modal_open();
            if (overlay_open || self.image_view.is_some()) && !self.previous_placements.is_empty() {
                kitty::clear_all();
                self.previous_placements.clear();
            }
            // While the viewer is open and its pixels are already placed, it's a
            // STATIC takeover — skip redraws (a redraw would need to re-place the
            // image, and nothing else on screen is changing).
            let viewer_static = self.image_view.is_some() && self.image_placed;
            // Input paints immediately; streaming/async changes coalesce onto the
            // render tick (≤ render_hz); idle frames draw nothing.
            if !viewer_static && (immediate || (is_render && dirty)) {
                terminal.draw(|f| self.draw(f))?;
                dirty = false;
                self.last_frame_at = Instant::now();
                // --- full-screen viewer: place pixels once ---
                if self.image_view.is_some() && !self.image_placed {
                    if let Some(path) = self.image_view.clone() {
                        let b = self.image_body;
                        if let Some(seq) = kitty::place_png_at(&path, b.x, b.y, b.width, b.height) {
                            kitty::emit(&seq);
                        }
                        self.image_placed = true;
                    }
                }
                // --- inline images: collect, diff, emit ---
                //
                // kitty images float ABOVE ratatui's cell buffer, so ratatui
                // repainting a row does not erase pixels sitting on it. Any
                // placement that disappears or moves must therefore be cleared
                // explicitly, or scrolling smears stale images down the pane.
                //
                // Retransmitting every frame would re-upload the PNG at the
                // render cadence, so: unchanged set → emit nothing; pure
                // additions (nothing removed/moved) → place only the new ones;
                // anything removed or moved → one CLEAR_ALL, then re-place the
                // whole visible set.
                if self.image_view.is_none() && !overlay_open {
                    // Only the painted center owns graphics. Hidden component
                    // placement lists are historical draw output and must not
                    // bleed over Graph/Workflow or the opposite center. A
                    // too-small frame clears `r_center`, producing an empty set.
                    let current = visible_image_placements(
                        self.center,
                        self.r_center,
                        self.chat.image_placements(),
                        self.editor.image_placements(),
                    );
                    if current != self.previous_placements {
                        let purely_additive = self
                            .previous_placements
                            .iter()
                            .all(|old| current.contains(old));
                        if !purely_additive && !self.previous_placements.is_empty() {
                            kitty::clear_all();
                        }
                        for placement in &current {
                            let already_on_screen =
                                purely_additive && self.previous_placements.contains(placement);
                            if already_on_screen {
                                continue;
                            }
                            let rect = placement.rect;
                            if let Some(seq) = kitty::place_png_at(
                                &placement.path,
                                rect.x,
                                rect.y,
                                rect.width,
                                rect.height,
                            ) {
                                kitty::emit(&seq);
                            }
                        }
                        self.previous_placements = current;
                    }
                }
            } else if self.image_view.is_none() && !overlay_open && self.image_view_was_open {
                // No redraw this iteration, but the viewer just closed: drop
                // stale placements so the next real draw starts clean.
                kitty::clear_all();
                self.previous_placements.clear();
            }
            self.image_view_was_open = self.image_view.is_some();
            if self.restart_requested && !self.should_quit {
                self.restart_requested = false;
                self.finish_restart(terminal).await?;
                if self.restart_plan.is_some() {
                    break;
                }
                dirty = true;
            }
        }
        // Captured before the OSC clear below. `clear()` drops the terminal's
        // resume record; it does not unbind the chat this process just left.
        let exit = CleanExit {
            session_id: self.session_id,
            daemon_url: self.client.base_url().to_string(),
        };
        // Only clear the OSC 7577 resume record on an explicit operator quit
        // (`Ctrl-Q` or `/quit`). If the loop ended because the terminal closed
        // (`events.next() == None`), keep the record so the terminal can resume
        // this exact session after a restart. `/restart` leaves `should_quit`
        // false so Rex keeps the pane record across the re-exec.
        if self.should_quit {
            self.resume.clear();
        }
        if let Some(plan) = self.restart_plan.take() {
            return Ok(RunOutcome::Restart(plan));
        }
        Ok(RunOutcome::Exited(exit))
    }

    /// Daemon currency, optional restart, then the installed-ocean plan.
    ///
    /// Blocking process work runs on `spawn_blocking`. The health wait sleeps
    /// with `tokio::time::sleep` between `poll_until` attempts.
    async fn finish_restart(&mut self, terminal: &mut tui::Tui) -> anyhow::Result<()> {
        let running_revision = self
            .client
            .health()
            .await
            .ok()
            .and_then(|health| health.revision);
        let installed_version = tokio::task::spawn_blocking(|| {
            let Some(binary) = daemon_boot::discover_binary() else {
                return String::new();
            };
            match std::process::Command::new(binary).arg("--version").output() {
                Ok(output) => String::from_utf8_lossy(&output.stdout).into_owned(),
                Err(_) => String::new(),
            }
        })
        .await
        .unwrap_or_default();
        if !restart::daemon_is_current(running_revision.as_deref(), &installed_version) {
            self.set_notice("restarting ocean-daemon; waiting for /health".to_string());
            terminal.draw(|frame| self.draw(frame))?;
            let outcome = tokio::task::spawn_blocking(move || {
                daemon_boot::restart_daemon_prod(running_revision.as_deref(), &installed_version)
            })
            .await
            .unwrap_or_else(|_| {
                daemon_boot::RestartDaemonOutcome::Failed("restart task panicked".into())
            });
            match outcome {
                daemon_boot::RestartDaemonOutcome::AlreadyCurrent => {}
                daemon_boot::RestartDaemonOutcome::Started => {
                    if !self.daemon_answers_health().await {
                        self.notice_restart_error("ocean-daemon did not answer /health");
                        return Ok(());
                    }
                }
                other => {
                    self.notice_restart_error(&restart_failure_label(&other));
                    return Ok(());
                }
            }
        }
        let path_env = std::env::var("PATH").ok();
        let home = Self::home_dir();
        let binary = tokio::task::spawn_blocking(move || {
            restart::resolve_ocean_binary(path_env.as_deref(), &home)
        })
        .await
        .ok()
        .flatten();
        let argv = restart::restart_argv(self.session_id, self.client.base_url());
        let Some(binary) = binary else {
            self.set_notice(format!("ocean binary not found {}", argv.join(" ")));
            return Ok(());
        };
        self.restart_plan = Some(RestartPlan {
            binary,
            argv,
            cwd: self.workspace_root.clone(),
        });
        Ok(())
    }

    /// Up to 30 health probes. Sleep sits outside `poll_until`.
    async fn daemon_answers_health(&self) -> bool {
        for attempt in 0..30 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            let up = self.client.health().await.is_ok();
            if daemon_boot::poll_until(|| up, 1) {
                return true;
            }
        }
        false
    }

    fn notice_restart_error(&mut self, detail: &str) {
        let argv = restart::restart_argv(self.session_id, self.client.base_url());
        self.set_notice(format!("{detail} {}", argv.join(" ")));
    }

    fn is_dictation_toggle_key(key: &crossterm::event::KeyEvent) -> bool {
        key.kind == KeyEventKind::Press
            && ((key.code == KeyCode::Char(' ') && key.modifiers == KeyModifiers::ALT)
            // Terminal.app and terminals without enhanced-key reporting may
            // encode macOS Option+Space as a literal non-breaking space.
            || (key.code == KeyCode::Char('\u{a0}') && key.modifiers.is_empty()))
    }

    /// Whoever types or clicks has seen how the chat on screen ended. A terminal
    /// that nobody touches leaves it to the other screens.
    fn on_input(&mut self, evt: CrosstermEvent) {
        if matches!(evt, CrosstermEvent::FocusGained | CrosstermEvent::FocusLost) {
            self.alerts.away = evt == CrosstermEvent::FocusLost;
            return;
        }
        let by_a_person = !matches!(evt, CrosstermEvent::Resize(..));
        self.on_crossterm(evt);
        if by_a_person {
            self.flow.open_chat = self.chat_on_screen();
            if let Some(chat) = self.flow.open_chat.filter(|_| self.flow.forget_open_chat()) {
                self.see_chat(chat);
            }
        }
    }

    fn chat_on_screen(&self) -> Option<AgentSessionId> {
        self.session_id.filter(|_| self.center == Center::Chat)
    }

    fn on_crossterm(&mut self, evt: CrosstermEvent) {
        // REPORT_EVENT_TYPES makes every enhanced-terminal key arrive again on
        // release. Space release owns the hold gesture; all other releases are
        // discarded before modal/global handlers can accidentally fire twice.
        if let CrosstermEvent::Key(key) = &evt {
            if key.kind == KeyEventKind::Release {
                if key.code == KeyCode::Char(' ') && self.space_hold.is_some() {
                    self.dispatch(Action::DictationHoldReleased);
                }
                return;
            }
        }

        // While the prompt box is a live capture meter, ordinary input stays
        // locked. Esc cancels; Option+Space stops the recording.
        if self.chat.dictation_blocks_input() {
            if let CrosstermEvent::Key(key) = &evt {
                if key.kind == KeyEventKind::Press
                    && key.modifiers.contains(KeyModifiers::CONTROL)
                    && key.code == KeyCode::Char('q')
                {
                    if let Some(id) = self.active_dictation_id {
                        self.dispatch(Action::DictationCancel { id });
                    }
                    self.should_quit = true;
                } else if key.kind == KeyEventKind::Press
                    && (key.code == KeyCode::Esc
                        || (key.modifiers.contains(KeyModifiers::CONTROL)
                            && key.code == KeyCode::Char('c')))
                {
                    if let Some(id) = self.active_dictation_id {
                        self.dispatch(Action::DictationCancel { id });
                    }
                } else if Self::is_dictation_toggle_key(key) {
                    self.dispatch(Action::DictationToggle);
                }
            }
            return;
        }

        // While `/v1/voice/stt` is transcribing in the background, the composer
        // stays usable: Esc cancels the pending transcription (keeping any
        // draft), while other keys fall through to the composer.
        if self.chat.dictation_transcribing() {
            if let CrosstermEvent::Key(key) = &evt {
                if key.kind == KeyEventKind::Press && key.code == KeyCode::Esc {
                    if let Some(id) = self.active_dictation_id {
                        self.dispatch(Action::DictationCancel { id });
                    }
                    return;
                }
            }
        }

        // The `/image` viewer is a full-screen takeover: esc/q/enter or a click
        // closes it; other keys are swallowed (no accidental composer input).
        if self.image_view.is_some() {
            match evt {
                CrosstermEvent::Key(k) => {
                    if matches!(k.code, KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter) {
                        self.image_view = None;
                    }
                    return;
                }
                CrosstermEvent::Mouse(m)
                    if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) =>
                {
                    self.image_view = None;
                    return;
                }
                CrosstermEvent::Resize(_, _) => {
                    // The static viewer owns its cell geometry. Clear and
                    // re-place it after the outer loop's immediate redraw.
                    if kitty::supported() {
                        kitty::clear_all();
                    }
                    self.image_body = Rect::default();
                    self.image_placed = false;
                    return;
                }
                _ => return,
            }
        }
        // The panel of `inspect.rs` is modal and has no text sink, so a paste must
        // not reach the composer beneath it.
        if let Some(panel) = &mut self.inspect {
            let trusted = match &evt {
                CrosstermEvent::Key(key) => panel.trusted_by(key),
                _ => None,
            };
            if let Some(skills) = trusted {
                self.trust_project(skills);
                return;
            }
            let closed = match evt {
                CrosstermEvent::Key(key) => panel.key(key),
                CrosstermEvent::Mouse(mouse) => panel.mouse(mouse),
                _ => false,
            };
            if closed {
                let enter = matches!(evt, CrosstermEvent::Key(key) if key.code == KeyCode::Enter);
                if let Some(command) = panel.command().filter(|_| enter) {
                    let _ = self.actions_tx.send(Action::CopyToClipboard(command));
                }
                self.inspect = None;
            }
            return;
        }
        // The `/memory` browser is modal (typing filters, so keys route here).
        if self.memory_open {
            match evt {
                CrosstermEvent::Key(k) => {
                    self.memory_key(k);
                    return;
                }
                CrosstermEvent::Mouse(m) => {
                    self.memory_mouse(m);
                    return;
                }
                CrosstermEvent::Paste(_) => return,
                _ => {}
            }
        }
        if self.rewind.is_some() && !matches!(evt, CrosstermEvent::Resize(..)) {
            self.rewind_event(&evt);
            return;
        }
        if self.connect.is_some() && !matches!(evt, CrosstermEvent::Resize(..)) {
            self.connect_event(&evt);
            return;
        }
        if self.devices.is_some() && !matches!(evt, CrosstermEvent::Resize(..)) {
            self.devices_event(&evt);
            return;
        }
        if self.logout.is_some() && !matches!(evt, CrosstermEvent::Resize(..)) {
            self.logout_event(&evt);
            return;
        }
        // The `/advisor` picker is modal, same as `/models`.
        if self.advisor_open {
            match evt {
                CrosstermEvent::Key(k) => {
                    self.advisor_key(k);
                    return;
                }
                CrosstermEvent::Mouse(m) => {
                    self.advisor_mouse(m);
                    return;
                }
                CrosstermEvent::Paste(_) => return,
                _ => {}
            }
        }
        // The startup chooser is modal until the operator selects a destination or
        // begins to type. Resume is its nested modal.
        if self.resume_open {
            match evt {
                CrosstermEvent::Key(k) => self.resume_key(k),
                CrosstermEvent::Mouse(m) => self.resume_mouse(m),
                // Keep the paste in the filter. Control characters are dropped
                // so a multiline paste cannot leak into the composer.
                CrosstermEvent::Paste(text) => {
                    for c in text.chars().filter(|c| !c.is_control()) {
                        self.resume_query.push(c);
                    }
                    self.resume_sel = 0;
                }
                _ => {}
            }
            return;
        }
        if self.launch_open {
            match evt {
                // Whoever types or pastes here writes a message.
                CrosstermEvent::Paste(_) => self.launch_open = false,
                CrosstermEvent::Key(k) if quits(&k) => {
                    self.should_quit = true;
                    return;
                }
                CrosstermEvent::Key(k) if starts_a_message(&k) => self.launch_open = false,
                CrosstermEvent::Key(k) => return self.launch_key(k),
                CrosstermEvent::Mouse(m) => return self.launch_mouse(m),
                _ => return,
            }
        }
        // `/permissions` is a daemon-owned modal picker. No input leaks to the
        // composer while the current mode is loading or a selection is saving.
        if self.permissions_open {
            match evt {
                CrosstermEvent::Key(k) => {
                    self.permissions_key(k);
                    return;
                }
                CrosstermEvent::Mouse(m) => {
                    self.permissions_mouse(m);
                    return;
                }
                CrosstermEvent::Paste(_) => return,
                _ => {}
            }
        }
        // The `/models` picker is modal: keys and mouse both drive it while
        // open (clicking a row selects/applies, clicking outside closes).
        if self.models_open {
            match evt {
                CrosstermEvent::Key(k) => {
                    self.models_key(k);
                    return;
                }
                CrosstermEvent::Mouse(m) => {
                    self.models_mouse(m);
                    return;
                }
                CrosstermEvent::Paste(text) => {
                    if let Some(field) = self
                        .models_pull_form
                        .as_mut()
                        .and_then(ModelPullForm::text_field)
                    {
                        field.push_str(text.trim());
                    }
                    return;
                }
                _ => {}
            }
        }
        // The `/settings` overlay is modal: while open, keys drive it and
        // everything else waits. (Mouse falls through — clicking outside is
        // harmless; Esc/q closes.)
        if self.settings_open {
            if let CrosstermEvent::Key(k) = evt {
                self.settings_key(k);
                return;
            }
            // No text sink — swallow pastes beneath the overlay.
            if matches!(evt, CrosstermEvent::Paste(_)) {
                return;
            }
        }
        // The `/providers` popup is modal too, and mutually exclusive with the
        // settings overlay: opening one closes the other.
        if self.providers_open {
            match &evt {
                CrosstermEvent::Key(k) => {
                    let k = *k;
                    self.providers_key(k);
                    return;
                }
                // API-key entry: a bracketed paste lands in the buffer as ONE
                // event (printable chars only). The old char-stream paste path
                // no longer fires now that bracketed paste is enabled, so
                // without this arm pasting a provider key would do nothing.
                CrosstermEvent::Paste(text) => {
                    if let ProvidersMode::KeyEntry { buffer, .. } = &mut self.providers_mode {
                        buffer.extend(text.chars().filter(|c| !c.is_control()));
                    }
                    return;
                }
                _ => {}
            }
        }
        // Mouse: a click focuses the pane under the cursor; wheel + clicks are
        // forwarded to whichever pane the cursor is over (CTRL behavior).
        if let CrosstermEvent::Mouse(m) = evt {
            let pos = (m.column, m.row);
            // Vertical rail splitters resize the sidebars. Clamp both rails so
            // the center workspace always retains its minimum width.
            match m.kind {
                MouseEventKind::Down(MouseButton::Left) if rect_has(self.r_split_sessions, pos) => {
                    self.dragging_sessions = true;
                    return;
                }
                MouseEventKind::Down(MouseButton::Left) if rect_has(self.r_split_tree, pos) => {
                    self.dragging_tree = true;
                    return;
                }
                MouseEventKind::Drag(MouseButton::Left) if self.dragging_sessions => {
                    let opposite = self.show_tree.then_some(self.tree_w);
                    let max = max_rail_width(self.r_body.width, opposite);
                    let candidate = m.column.saturating_sub(self.r_body.x);
                    self.sessions_w = candidate.clamp(MIN_RAIL_W, max);
                    return;
                }
                MouseEventKind::Drag(MouseButton::Left) if self.dragging_tree => {
                    let opposite = self.show_sessions.then_some(self.sessions_w);
                    let max = max_rail_width(self.r_body.width, opposite);
                    let candidate = self
                        .r_body
                        .right()
                        .saturating_sub(m.column.saturating_add(1));
                    self.tree_w = candidate.clamp(MIN_RAIL_W, max);
                    return;
                }
                MouseEventKind::Up(MouseButton::Left)
                    if self.dragging_sessions || self.dragging_tree =>
                {
                    self.dragging_sessions = false;
                    self.dragging_tree = false;
                    return;
                }
                _ => {}
            }
            // Terminal-dock resize: grab the horizontal splitter and drag it up
            // (taller) or down (shorter). Wins over pane routing while dragging.
            match m.kind {
                MouseEventKind::Down(_) if rect_has(self.r_split_term, pos) => {
                    self.dragging_term = true;
                    return;
                }
                MouseEventKind::Drag(_) if self.dragging_term => {
                    // The dock runs from just below the cursor to the bottom of
                    // the center column, so dropping the splitter on row `m.row`
                    // makes the dock exactly that tall.
                    let bottom = self.r_center_col.y + self.r_center_col.height;
                    let h = bottom.saturating_sub(m.row).saturating_sub(1);
                    self.term_h = h.clamp(MIN_TERM_H, max_term_h(self.r_center_col.height));
                    return;
                }
                MouseEventKind::Up(_) if self.dragging_term => {
                    self.dragging_term = false;
                    return;
                }
                _ => {}
            }
            // Title-bar buttons: a left click on a button fires it and stops —
            // it must never arm a text selection or fall through to panes.
            if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
                if let Some(btn) = self
                    .buttons
                    .iter()
                    .find(|(r, _)| rect_has(*r, pos))
                    .map(|(_, b)| *b)
                {
                    self.press(btn);
                    return;
                }
            }
            // Mouse text selection: holding the left button and dragging sweeps
            // a linear (terminal-style) selection, but BOUND to the content
            // pane where the Down landed — a sweep never crosses into a sibling
            // lane. Releasing auto-copies the swept text. A plain click (down +
            // up, no drag) falls through to the panes untouched.
            match m.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    // Arm only inside a content pane; a Down on a title/status/
                    // breadcrumb row or a splitter arms nothing AND clears any
                    // stale arm so an interrupted mouse sequence can't leak.
                    self.selection = None;
                    match self.pane_rect_at(pos) {
                        Some(rect) => {
                            self.selection_space = self.selection_space(rect);
                            self.selection_rows.clear();
                            self.sel_press =
                                Some(self.selection_point(pos, rect, self.selection_space));
                            self.sel_rect = Some(rect);
                        }
                        None => {
                            self.sel_press = None;
                            self.sel_rect = None;
                            self.selection_rows.clear();
                            self.selection_space = SelectionSpace::Screen;
                        }
                    }
                }
                MouseEventKind::Drag(MouseButton::Left) => {
                    if let Some(anchor) = self.sel_press {
                        if let Some(rect) = self.sel_rect {
                            // Clamp the head INTO the pane so sweeping past a
                            // border saturates at the lane edge.
                            self.selection = Some((
                                anchor,
                                self.selection_point(pos, rect, self.selection_space),
                            ));
                        }
                        return; // selection owns the drag; panes don't see it
                    }
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    let sel = self.selection.take();
                    let rect = self.sel_rect;
                    self.sel_press = None;
                    self.sel_rect = None;
                    if let (Some((a, b)), Some(rect)) = (sel, rect) {
                        let text = if self.selection_space != SelectionSpace::Screen {
                            let (left, right) = self.selection_columns(rect);
                            stable_selection_text(&self.selection_rows, a, b, left, right)
                        } else {
                            selection_text(
                                &self.frame_cells,
                                (a.0, a.1 as u16),
                                (b.0, b.1 as u16),
                                rect,
                            )
                        };
                        self.selection_rows.clear();
                        self.selection_space = SelectionSpace::Screen;
                        // A selection of pure padding copies nothing (and must
                        // not clobber the clipboard). Success is silent.
                        if !text.is_empty() {
                            if let Err(e) = copy_to_clipboard(&text) {
                                self.dispatch(Action::Error(format!("copy failed: {e}")));
                            }
                        }
                        return; // this Up ends a selection, not a click
                    }
                }
                _ => {}
            }
            let target = if rect_has(self.r_sessions, pos) {
                Some(Focus::Sessions)
            } else if rect_has(self.r_tree, pos) {
                Some(Focus::Tree)
            } else if rect_has(self.r_term, pos) {
                Some(Focus::Term)
            } else if rect_has(self.r_center, pos) {
                Some(Focus::Center)
            } else {
                None
            };
            if let Some(t) = target {
                // A click on a side rail is handled by the rail but leaves the
                // keyboard on the composer: clicking the workflow graph or the
                // session list to look at it must not strand typing, Enter and
                // Esc there. The rails stay keyboard-reachable with ⌃⌥1 / ⌃⌥2.
                if matches!(m.kind, MouseEventKind::Down(_))
                    && !matches!(t, Focus::Sessions | Focus::Tree)
                {
                    self.focus_to(t);
                }
                let action = match t {
                    Focus::Sessions => self.rail.handle_mouse(m),
                    Focus::Tree => match self.right_rail_mode {
                        RightRailMode::Files => self.tree.handle_mouse(m),
                        RightRailMode::Usage => self.usage.handle_mouse(m),
                        RightRailMode::Flow => self.flow.handle_mouse(m),
                    },
                    Focus::Term => self.pty.handle_mouse(m),
                    Focus::Center => match self.center {
                        Center::Chat => self.chat.handle_mouse(m),
                        Center::Editor => self.editor.handle_mouse(m),
                        Center::Graph => self.graph.handle_mouse(m),
                        Center::WorkflowGraph => self.workflow_graph.handle_mouse(m),
                        Center::Board => self.board.handle_mouse(m),
                    },
                };
                if let Some(a) = action {
                    self.dispatch(a);
                }
            }
            return;
        }
        if let CrosstermEvent::Key(k) = evt {
            let chat_focused = self.focus == Focus::Center && self.center == Center::Chat;
            if chat_focused && Self::is_dictation_toggle_key(&k) {
                self.dispatch(Action::DictationToggle);
                return;
            }
            if self.hold_to_dictate
                && chat_focused
                && k.code == KeyCode::Char(' ')
                && k.modifiers.is_empty()
            {
                if self.space_hold.is_some() {
                    return; // ignore enhanced-protocol repeat while armed/hot
                }
                if k.kind == KeyEventKind::Press && self.chat.can_start_dictation() {
                    self.dispatch(Action::DictationHoldPressed);
                    return;
                }
            }
            if quits(&k) {
                self.should_quit = true;
                return;
            }
            // ⌃C: standard terminal interrupt. Inside the embedded terminal
            // dock it belongs to the shell PTY; everywhere else it stops an
            // active turn (or clears the composer when idle).
            if k.modifiers.contains(KeyModifiers::CONTROL)
                && k.code == KeyCode::Char('c')
                && self.focus != Focus::Term
            {
                if self.chat.is_busy() || self.active_request_id.is_some() || self.interrupt_pending
                {
                    self.center = Center::Chat;
                    self.focus_to(Focus::Center);
                    self.dispatch(Action::InterruptTurn);
                } else if self.focus == Focus::Center && self.center == Center::Chat {
                    if self.chat.clear_input() {
                        self.set_notice("input cleared".into());
                    } else {
                        self.set_notice("press Ctrl-Q to quit".into());
                    }
                } else {
                    self.center = Center::Chat;
                    self.focus_to(Focus::Center);
                }
                return;
            }
            if k.modifiers.contains(KeyModifiers::CONTROL)
                && k.code == KeyCode::Char('v')
                && self.focus == Focus::Center
                && self.center == Center::Chat
            {
                self.capture_clipboard_image();
                return;
            }
            // Tab cycles focus across the VISIBLE panes (never hides anything).
            // Tab: skip focus-cycling when the chat palettes are open so Tab
            if k.code == KeyCode::Tab
                && self.focus == Focus::Center
                && self.center == Center::Chat
                && self.chat.wants_tab()
            {
                // Let Tab through to ChatComponent; don't cycle focus.
            } else if k.code == KeyCode::Tab && self.focus != Focus::Term {
                self.cycle_focus();
                return;
            }
            if k.modifiers.contains(KeyModifiers::CONTROL)
                && k.modifiers.contains(KeyModifiers::ALT)
            {
                match k.code {
                    KeyCode::Char('1') => return self.focus_to(Focus::Sessions),
                    KeyCode::Char('2') => return self.focus_to(Focus::Tree),
                    KeyCode::Char('3') => {
                        self.center = Center::Chat;
                        return self.focus_to(Focus::Center);
                    }
                    KeyCode::Char('4') => {
                        if self.editor.has_tabs() {
                            self.center = Center::Editor;
                        }
                        return self.focus_to(Focus::Center);
                    }
                    KeyCode::Char('5') => {
                        // Graph toggles over the center, exactly like CTRL's
                        // show_graph; toggling off returns to chat/editor.
                        self.center = if self.center == Center::Graph {
                            if self.editor.has_tabs() {
                                Center::Editor
                            } else {
                                Center::Chat
                            }
                        } else {
                            Center::Graph
                        };
                        return self.focus_to(Focus::Center);
                    }
                    KeyCode::Char('6') => {
                        return self.show_terminal();
                    }
                    // ⌃⌥↑ / ⌃⌥↓ — stretch / shrink the terminal dock.
                    KeyCode::Up => return self.resize_term(2),
                    KeyCode::Down => return self.resize_term(-2),
                    _ => {}
                }
            }
            // Esc escape hatch: ⌃⌥N are dead on the wire in legacy terminals
            // (Ctrl+3 IS ESC), so a keyboard-only user gets stranded in the
            // editor/graph/terminal. Esc gets them back to chat from anywhere.
            if k.code == KeyCode::Esc {
                match self.focus {
                    // Chat owns Esc (its `/` palette dismiss) — don't intercept.
                    Focus::Center if self.center == Center::Chat => {}
                    // The board's one-line input owns Esc too (cancel the
                    // draft); a board with no open input falls through to the
                    // escape hatch below like every other center surface.
                    Focus::Center
                        if self.center == Center::Board && self.board.has_open_input() => {}
                    // So does the editor's question about a changed file.
                    Focus::Center
                        if self.center == Center::Editor && self.editor.question().is_some() => {}
                    // Editor/graph and the side rails → straight back to chat.
                    // While a turn runs, the same Esc also stops it: Esc means
                    // "stop" wherever the keyboard happens to be.
                    Focus::Center | Focus::Sessions | Focus::Tree => {
                        self.center = Center::Chat;
                        self.focus_to(Focus::Center);
                        if self.chat.is_busy() || self.active_request_id.is_some() {
                            self.dispatch(Action::InterruptTurn);
                        }
                        return;
                    }
                    // Terminal: a single Esc belongs to the shell, so leaving the
                    // dock takes a double-Esc. First Esc arms the latch and is
                    // still forwarded to the PTY (fall through); the second leaves.
                    Focus::Term => {
                        if self.esc_armed {
                            self.esc_armed = false;
                            return self.focus_to(Focus::Center);
                        }
                        self.esc_armed = true;
                    }
                }
            } else if self.focus == Focus::Term {
                // Any non-Esc key in the terminal disarms the double-Esc latch.
                self.esc_armed = false;
            }
        }
        // Finder and terminal drag/drop paste local files as newline-separated
        // paths. Recognize the payload only when every nonblank line is a
        // supported existing image; ordinary path-like prose remains composer text.
        if self.focus == Focus::Center && self.center == Center::Chat {
            if let CrosstermEvent::Paste(text) = &evt {
                if let Some(paths) = pasted_image_paths(text) {
                    self.load_image_paths(paths);
                    return;
                }
            }
        }
        let action = match self.focus {
            Focus::Sessions => self.rail.handle_event(&evt),
            Focus::Tree => match self.right_rail_mode {
                RightRailMode::Files => self.tree.handle_event(&evt),
                RightRailMode::Usage => self.usage.handle_event(&evt),
                RightRailMode::Flow => self.flow.handle_event(&evt),
            },
            Focus::Term => self.pty.handle_event(&evt),
            Focus::Center => match self.center {
                Center::Chat => self.chat.handle_event(&evt),
                Center::Editor => self.editor.handle_event(&evt),
                Center::Graph => self.graph.handle_event(&evt),
                Center::WorkflowGraph => self.workflow_graph.handle_event(&evt),
                Center::Board => self.board.handle_event(&evt),
            },
        };
        if let Some(a) = action {
            self.dispatch(a);
        }
    }

    fn cycle_focus(&mut self) {
        let next = match self.focus {
            Focus::Sessions => Focus::Center,
            Focus::Center => {
                if self.pty.is_active() {
                    Focus::Term
                } else {
                    Focus::Tree
                }
            }
            Focus::Term => Focus::Tree,
            Focus::Tree => Focus::Sessions,
        };
        self.focus_to(next);
    }

    /// Record an ephemeral status notice and stamp it for expiry. Every writer
    /// of `status` goes through here so the TTL clock always restarts.
    pub(super) fn set_notice(&mut self, s: String) {
        self.status = s;
        self.status_at = Instant::now();
    }

    /// Clear a notice older than [`STATUS_TTL`] as of `now`. Returns true when
    /// the row changed and needs a repaint. Parametric in `now` so tests can
    /// prove expiry without sleeping.
    fn expire_status(&mut self, now: Instant) -> bool {
        if !self.status.is_empty() && now.duration_since(self.status_at) >= STATUS_TTL {
            self.status.clear();
            true
        } else {
            false
        }
    }

    /// Advance tick-driven state; returns whether the frame must be repainted.
    ///
    /// Only a real change marks the frame dirty: PTY output, editor settling,
    /// an expiring notice, a changed Files listing, FLOW rail text that the
    /// clock moved, or clock-driven text (`clock_repaint_interval`). A busy
    /// turn or a live shell alone does not: their changes arrive as actions
    /// or PTY bytes. Gating on them repainted identical frames at the 30 Hz
    /// tick for as long as a turn ran or a shell stayed open (~25-40% of a
    /// core on a 4-core host with a long transcript).
    fn on_tick(&mut self, now: Instant, wall: chrono::DateTime<chrono::Utc>) -> bool {
        let mut dirty = self.models_poll_loads(now);
        dirty |= self.card_tick();
        self.connect_tick(now);
        if let Some(id) = self
            .space_hold
            .as_ref()
            .filter(|hold| {
                !hold.started && now.saturating_duration_since(hold.pressed_at) >= DICTATION_HOLD
            })
            .map(|hold| hold.id)
        {
            self.dispatch(Action::DictationHoldActivated { id });
            dirty = true;
        }
        if let Some(a) = self.pty.tick() {
            self.dispatch(a);
            dirty = true;
        }
        if self.focus == Focus::Term && !self.pty.is_active() {
            self.focus_to(Focus::Center); // the last shell ended
        }
        self.flow_poll.set_looked_at(self.flow_rail_visible());
        if let Some(a) = self.editor.tick() {
            self.dispatch(a);
            dirty = true;
        }
        // Notices are transient: past STATUS_TTL the bottom row returns to its
        // minimal (model-only) idle set.
        if self.expire_status(now) {
            dirty = true;
        }
        // Live-reflect files the agent (or the terminal) creates in the Files
        // sidebar without a manual refresh. Throttled to a couple of cheap
        // read_dirs a second; an unchanged listing does not repaint.
        if now.saturating_duration_since(self.last_tree_scan) >= TREE_SCAN_EVERY {
            if self.tree.rescan() {
                dirty = true;
            }
            // Elapsed labels count seconds, then minutes after an hour: check once
            // a second whether the text would differ rather than repainting on a
            // fixed cadence.
            let now_ms = u64::try_from(wall.timestamp_millis()).unwrap_or_default();
            if self.chat.clock_moved(now_ms)
                || (self.flow_rail_visible() && self.flow.clock_moved(wall))
            {
                dirty = true;
            }
            self.request_git_status();
            self.last_tree_scan = now;
        }
        dirty
            || clock_boundary_crossed(
                self.clock_origin,
                self.last_frame_at,
                now,
                self.clock_repaint_interval(),
            )
    }

    /// The longest a frame may stand while on-screen text changes with the
    /// clock alone, with no input, action or PTY output to mark it dirty.
    fn clock_repaint_interval(&self) -> Duration {
        if self.chat.dictation_is_active() {
            SPINNER_REPAINT
        } else {
            MINUTES_REPAINT
        }
    }

    /// Whether the right rail is painting the FLOW list (live elapsed labels,
    /// plus the host and factory cards).
    fn flow_rail_visible(&self) -> bool {
        self.show_tree && self.right_rail_mode == RightRailMode::Flow
    }

    /// Whether dispatching `action` can change what is on screen. Background
    /// polls that report what is already shown must not force a full repaint;
    /// everything else conservatively does. Call before `dispatch`.
    fn action_repaints(&self, action: &Action) -> bool {
        match action {
            // Polled on every tree tick; a stale generation is discarded.
            Action::GitStatusLoaded { generation, status } => {
                *generation == self.git_status_generation && *status != self.git_status
            }
            // Polled every 5 or 30 s; drawn only on the FLOW rail, which a new
            // list can reveal.
            Action::FlowRunning(answer) => self.flow.differs(answer),
            Action::FlowPrograms(programs) => {
                self.flow_rail_visible() && programs != self.flow.programs()
            }
            Action::FlowHost(host) => {
                self.flow_rail_visible() && host.as_deref() != self.flow.host.as_ref()
            }
            Action::FlowFactory(factory) => {
                self.flow_rail_visible() && *factory != self.flow.factory
            }
            Action::ObservatorySnapshot(_)
            | Action::ObservatoryEvent(_)
            | Action::ObservatoryDisconnected => self.center == Center::WorkflowGraph,
            _ => true,
        }
    }

    /// Snapshot the bottom row's inputs. The displayed model prefers the
    /// operator's explicit selection (`/model <id>`, the `/models` picker) so
    /// a pick shows instantly; the chat's turn-derived model is the fallback
    /// until the next `TurnStarted` confirms it.
    fn status_data(&self) -> StatusData<'_> {
        let model = self
            .model_override
            .as_deref()
            .or(self.chat.model())
            .or_else(|| (!self.models_current.is_empty()).then_some(self.models_current.as_str()));
        let model = model.map(|id| {
            self.models_picker
                .iter()
                .chain(&self.models_routes)
                .find(|entry| crate::shell::client::model_routes_match(&entry.id, id))
                .map_or(id, |entry| entry.label.as_str())
        });
        let recording = self
            .chat
            .dictation_recording_state()
            .map(|(elapsed, level)| RecordingStatus {
                elapsed_secs: elapsed.as_secs(),
                level,
                max_secs: dictation::max_capture_secs(),
            });
        StatusData {
            model,
            health: self.health.effective(),
            error: Some(self.status.as_str()),
            activity: self.chat.activity(),
            git: Some(&self.git_status),
            tok_per_s: self.chat.tok_per_s(),
            provider_footprint: self.chat.provider_footprint(),
            recording,
        }
    }

    /// Focus the terminal dock, with a shell in it. It is always unhidden,
    /// because focusing an invisible pane strands the keyboard.
    fn show_terminal(&mut self) {
        if self.pty.is_active() {
            self.show_term = true;
            self.focus_to(Focus::Term);
        } else {
            self.open_terminal(&PathBuf::from(&self.workspace_root), "");
        }
    }

    /// A new shell in `folder` that is given `line`, in front of an open one.
    fn open_terminal(&mut self, folder: &Path, line: &str) {
        match self.pty.open(folder, line) {
            Ok(()) => {
                self.show_term = true;
                self.focus_to(Focus::Term);
            }
            Err(error) => self.set_notice(format!("the terminal did not start: {error}")),
        }
    }

    fn set_tree_visible_by_operator(&mut self, visible: bool) {
        self.show_tree = visible;
        self.tree_auto_reveal_suppressed = !visible;
        if !visible && self.focus == Focus::Tree {
            self.focus_to(Focus::Center);
        }
    }

    /// A title-bar button press: rails and the terminal TOGGLE visibility;
    /// chat/editor/graph select the center surface. Toggle semantics are the
    /// buttons' contract — `Action::Navigate` (keys, `/` commands) always
    /// SHOWS; the buttons flip.
    fn press(&mut self, btn: Btn) {
        match btn {
            Btn::Sessions => {
                self.set_sessions_visible(!self.show_sessions);
                if !self.show_sessions && self.focus == Focus::Sessions {
                    self.focus_to(Focus::Center);
                }
            }
            Btn::Tree => {
                if self.show_tree && self.right_rail_mode == RightRailMode::Files {
                    self.set_tree_visible_by_operator(false);
                } else {
                    self.right_rail_mode = RightRailMode::Files;
                    self.set_tree_visible_by_operator(true);
                    self.focus_to(Focus::Tree);
                }
            }
            Btn::Term => {
                if !self.pty.is_active() {
                    self.show_terminal();
                } else {
                    self.show_term = !self.show_term;
                    if !self.show_term && self.focus == Focus::Term {
                        self.focus_to(Focus::Center);
                    }
                }
            }
            Btn::Chat => {
                self.center = Center::Chat;
                self.focus_to(Focus::Center);
            }
            Btn::Editor => {
                if self.editor.has_tabs() {
                    self.center = Center::Editor;
                }
                self.focus_to(Focus::Center);
            }
            Btn::Graph => {
                self.center = if matches!(self.center, Center::Graph | Center::WorkflowGraph) {
                    if self.editor.has_tabs() {
                        Center::Editor
                    } else {
                        Center::Chat
                    }
                } else {
                    Center::Graph
                };
                self.focus_to(Focus::Center);
            }
        }
    }

    /// `/board <room-key>` — ask the daemon for the room's board, then start the
    /// live tail strictly after the message that board reaches. The app owns the
    /// async boundary; the component goes on folding from there.
    fn open_board(&mut self, room_key: String) {
        self.board_generation = self.board_generation.wrapping_add(1);
        let generation = self.board_generation;
        if let Some(task) = self.board_stream_task.take() {
            task.abort();
        }
        self.board.begin(room_key.clone(), generation);
        self.center = Center::Board;
        self.focus_to(Focus::Center);
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        tokio::spawn(async move {
            let action = match client.open_room_board(&room_key).await {
                Ok(opened) => Action::BoardHydrated {
                    generation,
                    room_key,
                    board: Box::new(opened.board),
                    last_seq: opened.last_seq,
                },
                Err(message) => Action::BoardOpFailed {
                    generation,
                    message,
                },
            };
            let _ = tx.send(action);
        });
    }

    fn load_image_paths(&mut self, paths: Vec<PathBuf>) {
        let tx = self.actions_tx.clone();
        tokio::task::spawn_blocking(move || {
            let _ = tx.send(Action::ClipboardImages(read_image_paths(&paths)));
        });
    }

    fn capture_clipboard_image(&mut self) {
        let tx = self.actions_tx.clone();
        tokio::task::spawn_blocking(move || {
            let _ = tx.send(Action::ClipboardImages(
                read_clipboard_image().map(|image| vec![image]),
            ));
        });
    }

    fn request_git_status(&mut self) {
        if self.git_status_in_flight {
            return;
        }
        self.git_status_in_flight = true;
        let generation = self.git_status_generation;
        let root = PathBuf::from(&self.workspace_root);
        let tx = self.actions_tx.clone();
        tokio::task::spawn_blocking(move || {
            let status = git::status(&root);
            let _ = tx.send(Action::GitStatusLoaded { generation, status });
        });
    }

    fn dispatch(&mut self, action: Action) {
        // The session rail's existing event is an intent. It must not reach
        // child components (which clear session-scoped state) until the old
        // operation is authoritatively settled.
        let mut action = match action {
            Action::NewSessionInProject { cwd } => Action::RequestNewSession { cwd: Some(cwd) },
            other => other,
        };
        if let Action::PendingPermissions(permissions) = &mut action {
            let Some(session_id) = self.session_id else {
                return;
            };
            permissions.retain(|permission| permission.session_id == Some(session_id.0));
        }
        let completed_submission_id = match &action {
            Action::TurnSendFailed { submission_id, .. }
            | Action::TurnSessionBusy { submission_id, .. }
            | Action::TurnAccepted { submission_id, .. }
            | Action::TurnOutcomeUnknown { submission_id, .. } => Some(*submission_id),
            _ => None,
        };
        if completed_submission_id.is_some_and(|id| !self.chat.has_pending_submission(id)) {
            // Most stale completions must not touch a newer transcript, images,
            // Herdr lifecycle, or busy state. Outcome-unknown is the exception:
            // its originating session remains unsafe to resubmit even when a
            // history replacement cleared the local optimistic tag while the
            // HTTP future was still pending.
            if let Action::TurnOutcomeUnknown {
                session_id, err, ..
            } = &action
            {
                self.sessions_with_unknown_turn_outcome.insert(*session_id);
                if self.session_id == Some(*session_id) {
                    self.chat.adopt_active_turn();
                    self.set_notice(errfmt::humanize(err));
                    self.spawn_session_activity_probe(
                        *session_id,
                        self.session_binding_generation,
                        0,
                        false,
                        true,
                    );
                }
            }
            return;
        }
        let tray_was_visible = self.tray.is_visible();
        let mut follow_up = None;
        let mut settle_new_session_after_update = false;
        let mut settle_interrupt_send_after_update = false;
        match &action {
            Action::Quit => {
                self.herdr.release();
                self.resume.clear();
                self.should_quit = true;
                return;
            }
            Action::Restart => {
                if let Some(text) = restart::turn_blocks_restart(self.chat.is_busy()) {
                    self.set_notice(text.to_string());
                    return;
                }
                self.restart_requested = true;
                return;
            }
            Action::SetSessionTitle(title) => {
                if let Some(session_id) = self.session_id {
                    self.session_title_generation = self.session_title_generation.wrapping_add(1);
                    let generation = self.session_title_generation;
                    let state = self.session_title_saves.entry(session_id).or_default();
                    state.latest_generation = generation;
                    let already_running = state.in_flight_generation.is_some();
                    if already_running {
                        state.queued = Some((generation, title.clone()));
                    } else {
                        state.in_flight_generation = Some(generation);
                        state.queued = None;
                        self.start_session_title_save(session_id, generation, title.clone());
                    }
                    self.set_notice(
                        if self.chat.is_busy() || self.compacting_session == Some(session_id) {
                            "rename queued · waiting for active session operation".into()
                        } else if already_running {
                            "rename queued · waiting for prior rename".into()
                        } else {
                            "renaming session…".into()
                        },
                    );
                } else {
                    self.set_notice("no session yet — send a message first".into());
                }
            }
            Action::SessionTitleWaiting {
                session_id,
                generation,
            } => {
                if self.session_id == Some(*session_id)
                    && self.session_title_saves.get(session_id).is_some_and(|s| {
                        s.in_flight_generation == Some(*generation)
                            && s.latest_generation == *generation
                    })
                {
                    self.set_notice("rename queued · waiting for active session operation".into());
                }
            }
            Action::SessionTitleResolved {
                session_id,
                generation,
                result,
            } => {
                let Some(state) = self.session_title_saves.get_mut(session_id) else {
                    return;
                };
                if state.in_flight_generation != Some(*generation) {
                    return;
                }
                state.in_flight_generation = None;
                let confirmed = result
                    .as_ref()
                    .ok()
                    .filter(|s| s.session_id == *session_id && !s.title.trim().is_empty())
                    .map(|s| s.title.clone());
                if let Some(title) = confirmed.as_ref() {
                    state.last_confirmed = Some(title.clone());
                }
                if state.latest_generation != *generation {
                    if let Some((next_gen, next_title)) = state.queued.take() {
                        state.in_flight_generation = Some(next_gen);
                        self.start_session_title_save(*session_id, next_gen, next_title);
                        return;
                    }
                }
                let fallback = state.last_confirmed.take();
                self.session_title_saves.remove(session_id);
                match (confirmed, result) {
                    (Some(title), _) => {
                        self.apply_confirmed_session_title(*session_id, &title);
                        if self.session_id == Some(*session_id) {
                            self.set_notice(format!("session renamed · {title}"));
                        }
                    }
                    (None, other) => {
                        if let Some(title) = fallback {
                            self.apply_confirmed_session_title(*session_id, &title);
                        }
                        if self.session_id == Some(*session_id) {
                            let msg = match other {
                                Err(e) => {
                                    format!("could not rename session · {}", errfmt::humanize(e))
                                }
                                Ok(_) => "could not rename session".into(),
                            };
                            self.set_notice(msg);
                        }
                    }
                }
            }
            Action::Status(s) => self.set_notice(s.clone()),
            Action::Error(s) => self.set_notice(errfmt::humanize(s)),
            // Typed health: each source clears independently; the effective
            // degraded condition renders in the bottom row while ANY source
            // remains degraded. Recovery renders nothing.
            Action::HealthDegraded { source, condition } => {
                self.health.degrade(*source, condition.clone())
            }
            Action::InstalledUpdateNotice(notice) => {
                self.installed_update_notice.clone_from(notice);
            }
            Action::HealthRecovered(source) => {
                self.health.recover(*source);
                match source {
                    HealthSource::Daemon => self.request_project_commands(),
                    HealthSource::Sse => self.ask_again(),
                }
            }
            Action::ObservatorySnapshot(snapshot) => {
                let graph = &mut self.workflow_graph.graph;
                graph.replace_snapshot((**snapshot).clone());
            }
            Action::ObservatoryEvent(event) => {
                self.workflow_graph.graph.apply_event((**event).clone());
            }
            Action::ObservatoryDisconnected => {
                self.workflow_graph.graph.mark_disconnected();
            }
            Action::FlowRunning(answer) => {
                self.see_wait(answer);
                self.flow.open_chat = self.chat_on_screen();
                let news = self.flow.set_running(answer.clone());
                if news && !self.show_tree && !self.tree_auto_reveal_suppressed {
                    self.right_rail_mode = RightRailMode::Flow;
                    self.show_tree = true;
                    self.apply_focus();
                }
            }
            Action::FlowPrograms(programs) => self.flow.set_programs(programs.clone()),
            Action::FlowHost(host) => self.flow.host = host.as_deref().cloned(),
            Action::FlowFactory(factory) => self.flow.factory = *factory,
            Action::OpenChat { id, folder } => {
                if self.session_id == Some(*id) {
                    self.see_chat(*id);
                    self.center = Center::Chat;
                    self.focus_to(Focus::Center);
                } else {
                    let folder = folder.clone();
                    self.dispatch(Action::ResumeSession {
                        id: *id,
                        cwd: folder.unwrap_or_else(|| PathBuf::from(&self.workspace_root)),
                    });
                }
            }
            Action::ResumeProgram { folder, command } => {
                if folder.is_dir() {
                    self.open_terminal(folder, &format!("{command}\r"));
                } else {
                    self.set_notice(format!("the folder is gone: {}", folder.display()));
                }
            }
            Action::SeeEntry(id) => {
                let (client, poll) = (self.client.clone(), self.flow_poll.clone());
                let (id, tx) = (id.clone(), self.actions_tx.clone());
                tokio::spawn(async move {
                    if let Err(error) = client.see(&id, &poll).await {
                        let _ = tx.send(Action::Error(error));
                    }
                });
            }
            Action::OpenWorkflowGraph => {
                self.center = Center::WorkflowGraph;
                self.focus_to(Focus::Center);
            }
            Action::WorkflowGraphCommand(command) => {
                self.workflow_graph.graph.apply_command(*command);
            }
            // Chat unwinds busy + restores the prompt (see its update arm);
            // the status line carries the humanized error.
            Action::TurnSendFailed {
                submission_id, err, ..
            } if self.chat.has_pending_submission(*submission_id) => {
                settle_interrupt_send_after_update = true;
                self.pending_images.append(&mut self.in_flight_images);
                self.active_request_id = None;
                self.pending_permission_submit = None;
                self.interrupt_pending = false;
                if self.session_id.is_none() {
                    if let Some(queue_generation) = self
                        .pending_model_pin
                        .as_ref()
                        .filter(|pending| pending.session_id.is_none())
                        .map(|pending| pending.queue_pause_generation)
                    {
                        self.pending_model_pin = None;
                        self.chat.abandon_model_queued_prompt(queue_generation);
                    }
                }
                settle_new_session_after_update = self
                    .pending_new_session
                    .as_ref()
                    .is_some_and(|pending| pending.session_id == self.session_id);
                self.set_notice(errfmt::humanize(err));
            }
            Action::TurnSessionBusy {
                submission_id,
                session_id,
                binding_generation,
                ..
            } if self.chat.has_pending_submission(*submission_id) => {
                self.pending_images.append(&mut self.in_flight_images);
                self.pending_permission_submit = None;
                self.set_notice("session is still working — prompt preserved".into());
                if self.session_id == Some(*session_id)
                    && self.session_binding_generation == *binding_generation
                {
                    self.spawn_session_activity_probe(
                        *session_id,
                        *binding_generation,
                        100,
                        true,
                        true,
                    );
                    self.kick_pending_new_session_reconciliation();
                }
            }
            Action::TurnAccepted {
                submission_id,
                turn_id,
            } if self.chat.has_pending_submission(*submission_id) => {
                self.in_flight_images.clear();
                let already_finished = self
                    .chat
                    .acceptance_already_finished(*submission_id, *turn_id);
                if already_finished {
                    if !self.chat.has_newer_active_observed_turn(*turn_id) {
                        settle_interrupt_send_after_update = true;
                        // The terminal event won the race; do not resurrect its id
                        // as a live cancellation target after it already settled.
                        self.active_request_id = None;
                        self.pending_permission_submit = None;
                        self.interrupt_pending = false;
                        self.herdr.resolve_activity();
                        if let Some(pending) = self.pending_new_session.as_mut() {
                            if pending.session_id == self.session_id
                                && pending.binding_generation == self.session_binding_generation
                            {
                                pending.request_id = Some(turn_id.0);
                                settle_new_session_after_update = true;
                            }
                        }
                    }
                } else {
                    // The acknowledgement is just as authoritative as
                    // TurnStarted: its turn id is the daemon request id. This
                    // closes the window where an immediate Esc had nothing it
                    // could cancel.
                    self.active_request_id = Some(turn_id.0);
                    if self.request_awaits_permission(turn_id.0) {
                        self.claim_permission_token(turn_id.0);
                    }
                    if self.pending_new_session.as_ref().is_some_and(|pending| {
                        pending.session_id == self.session_id
                            && pending.binding_generation == self.session_binding_generation
                    }) {
                        self.set_pending_new_session_request(turn_id.0);
                        self.start_pending_new_session_cancel(turn_id.0);
                    } else if self.interrupt_pending {
                        self.request_turn_interrupt();
                    }
                }
            }
            Action::TurnOutcomeUnknown {
                submission_id,
                session_id,
                err,
            } if self.chat.has_pending_submission(*submission_id) => {
                // The daemon may have accepted the turn; never replay an image
                // attachment or unlock the composer from the POST result alone.
                // Reconcile against the authoritative fenced session snapshot:
                // active operations return 409 and keep probing; an idle
                // snapshot clears the latch without risking a duplicate turn.
                self.in_flight_images.clear();
                self.set_notice(errfmt::humanize(err));
                self.sessions_with_unknown_turn_outcome.insert(*session_id);
                if self.session_id == Some(*session_id) {
                    // A first turn mints and binds its session before the POST
                    // acknowledgement resolves, which legitimately advances the
                    // binding generation captured at submit time. Probe the
                    // current binding for the same session identity.
                    self.spawn_session_activity_probe(
                        *session_id,
                        self.session_binding_generation,
                        100,
                        false,
                        true,
                    );
                    self.kick_pending_new_session_reconciliation();
                }
            }
            Action::TurnEndedUnheard {
                submission_id,
                session_id,
            } if self.chat.has_pending_submission(*submission_id) => {
                self.handle_session_invalidation(
                    *session_id,
                    self.session_binding_generation,
                    "the turn has ended meanwhile · synchronizing context…",
                );
            }
            Action::RequestNewSession { cwd } => {
                self.pending_interrupt_send = None;
                if let Some(pending) = self.pending_new_session.as_mut() {
                    // Keep the old session bound even if the UI's busy bit has
                    // cleared; repeating `/new` is the retry affordance after
                    // bounded reconciliation backoff.
                    pending.sync_retry_count = 0;
                    pending.cancel_attempts = 0;
                    pending.reconciliation_paused = false;
                    if cwd.is_some() {
                        pending.cwd = cwd.clone();
                    }
                    self.set_notice("retrying new session after checking active turn…".into());
                    self.kick_pending_new_session_reconciliation();
                } else if self.chat.is_busy() {
                    self.new_session_generation = self.new_session_generation.wrapping_add(1);
                    self.chat.prepare_new_session();
                    self.pending_new_session = Some(PendingNewSession {
                        generation: self.new_session_generation,
                        session_id: self.session_id,
                        binding_generation: self.session_binding_generation,
                        request_id: self.active_request_id,
                        cancel_attempts: 0,
                        cancel_in_flight: false,
                        sync_in_flight: false,
                        sync_retry_count: 0,
                        reconciliation_paused: false,
                        cwd: cwd.clone(),
                        settled: false,
                    });
                    self.set_notice("cancelling active turn before starting a new session…".into());
                    if let Some(request_id) = self.active_request_id {
                        self.start_pending_new_session_cancel(request_id);
                    } else {
                        self.kick_pending_new_session_reconciliation();
                    }
                } else {
                    if cwd
                        .as_ref()
                        .is_some_and(|cwd| !self.set_active_project(cwd.clone()))
                    {
                        return;
                    }
                    follow_up = Some(Action::NewSession);
                }
            }
            Action::NewSessionCancelFinished {
                generation,
                session_id,
                binding_generation,
                request_id,
                result,
            } => {
                let owns_cancel = self.pending_new_session.as_ref().is_some_and(|pending| {
                    pending.generation == *generation
                        && pending.session_id == Some(*session_id)
                        && pending.binding_generation == *binding_generation
                        && pending.request_id == Some(*request_id)
                        && pending.cancel_in_flight
                        && self.session_id == Some(*session_id)
                        && self.session_binding_generation == *binding_generation
                });
                if owns_cancel {
                    if let Some(pending) = self.pending_new_session.as_mut() {
                        pending.cancel_in_flight = false;
                    }
                    if let Err(error) = result {
                        self.set_notice(format!(
                            "cancel acknowledgement unavailable · waiting for authoritative session state · {}",
                            errfmt::humanize(error)
                        ));
                    }
                    self.start_pending_new_session_sync();
                }
            }
            Action::NewSessionSyncFinished {
                generation,
                session_id,
                binding_generation,
                result,
            } => {
                let owns_sync = self.pending_new_session.as_ref().is_some_and(|pending| {
                    pending.generation == *generation
                        && pending.session_id == Some(*session_id)
                        && pending.binding_generation == *binding_generation
                        && pending.sync_in_flight
                        && self.session_id == Some(*session_id)
                        && self.session_binding_generation == *binding_generation
                });
                if owns_sync {
                    if let Some(pending) = self.pending_new_session.as_mut() {
                        pending.sync_in_flight = false;
                    }
                    match result {
                        Ok(sync)
                            if sync.ok
                                && sync.session_id == session_id.0
                                && sync.snapshot.as_ref().is_some_and(|snapshot| {
                                    snapshot.session_id == session_id.0
                                })
                                && sync
                                    .fence
                                    .as_ref()
                                    .is_some_and(|fence| fence.event_id.is_some()) =>
                        {
                            settle_new_session_after_update = true;
                        }
                        _ => self.retry_pending_new_session_sync(),
                    }
                }
            }
            Action::SessionActivityProbeFinished {
                session_id,
                binding_generation,
                probe_generation,
                after_busy_rejection,
                active_was_observed,
                result,
            } => {
                if self.session_id == Some(*session_id)
                    && self.session_binding_generation == *binding_generation
                    && self.session_activity_probe_generation == *probe_generation
                    && !self.chat.has_pending_turn_submission()
                    && self.compacting_session != Some(*session_id)
                    && !self.sessions_requiring_sync.contains(session_id)
                {
                    if result.is_err() {
                        self.settle_opening();
                    }
                    match result {
                        Ok(sync) if sync.ok => {
                            let (installed, model_follow_up) =
                                match sync.snapshot.as_ref().zip(sync.fence.as_ref()) {
                                    Some((snapshot, fence)) => self.install_synchronized_session(
                                        *session_id,
                                        *binding_generation,
                                        snapshot,
                                        fence,
                                        sync.window.as_deref(),
                                        true,
                                    ),
                                    None => (false, None),
                                };
                            self.settle_opening();
                            if installed {
                                settle_interrupt_send_after_update = true;
                                self.herdr.resolve_activity();
                                follow_up = model_follow_up
                                    .or_else(|| self.chat.release_recovered_queued_prompt());
                            }
                            if installed && *after_busy_rejection {
                                self.set_notice(if follow_up.is_some() {
                                    "session ready — submitting preserved prompt".into()
                                } else {
                                    "session ready".into()
                                });
                            }
                        }
                        Ok(running) => {
                            self.install_running_session(running);
                            self.settle_opening();
                            self.wait_for_running_session(*session_id, *after_busy_rejection);
                        }
                        Err(error) if error.message.contains("session has an active operation") => {
                            self.wait_for_running_session(*session_id, *after_busy_rejection);
                        }
                        Err(_) if *active_was_observed => {
                            // Once activity was authoritatively observed, keep
                            // probing until a fenced snapshot succeeds even if
                            // the live stream already cleared its busy flag.
                            self.spawn_session_activity_probe(
                                *session_id,
                                *binding_generation,
                                1_000,
                                *after_busy_rejection,
                                true,
                            );
                        }
                        Err(_) => {
                            // Before activity is proven, the existing bound
                            // stream remains authoritative; probe transport
                            // noise must not invent a busy state.
                        }
                    }
                }
            }
            Action::BoundAgentEvent {
                session_id,
                binding_generation,
                stream_generation,
                event,
            } => {
                if self.session_id == Some(*session_id)
                    && self.session_binding_generation == *binding_generation
                    && self.stream_generation == *stream_generation
                {
                    let session_changed = matches!(
                        &**event,
                        AgentTurnEvent::Extension {
                            extension,
                            scope: Some(scope),
                            ..
                        } if extension == "ocean.session_changed" && scope == session_id
                    );
                    if matches!(
                        &**event,
                        AgentTurnEvent::TurnFinished {
                            session_id: finished_session,
                            ..
                        } if finished_session == session_id
                    ) {
                        self.sessions_with_unknown_turn_outcome.remove(session_id);
                    }
                    if session_changed {
                        follow_up = Some(Action::AgentStreamGap(*session_id));
                        self.handle_session_invalidation(
                            *session_id,
                            *binding_generation,
                            "session changed on another surface · synchronizing context…",
                        );
                    } else {
                        follow_up = Some(Action::AgentEvent(event.clone()));
                    }
                }
            }
            Action::BoundAgentStreamGap {
                session_id,
                binding_generation,
                stream_generation,
            } => {
                if self.session_id == Some(*session_id)
                    && self.session_binding_generation == *binding_generation
                    && self.stream_generation == *stream_generation
                {
                    follow_up = Some(Action::AgentStreamGap(*session_id));
                }
            }
            Action::BoundAgentReplayResetRequired {
                session_id,
                binding_generation,
                stream_generation,
            } => {
                if self.session_id == Some(*session_id)
                    && self.session_binding_generation == *binding_generation
                    && self.stream_generation == *stream_generation
                {
                    follow_up = Some(Action::AgentStreamGap(*session_id));
                    self.handle_session_invalidation(
                        *session_id,
                        *binding_generation,
                        "session event history changed · synchronizing authoritative context…",
                    );
                }
            }
            Action::Goal(update) => match self.session_id {
                None => self.set_notice("no session yet — send a message first".into()),
                Some(_) if self.goal_in_flight => {
                    self.set_notice("the last /goal is still in progress".into());
                }
                Some(session_id) => {
                    self.goal_in_flight = true;
                    let client = self.client.clone();
                    let tx = self.actions_tx.clone();
                    let update = update.clone();
                    tokio::spawn(async move {
                        let result = client.session_goal(session_id, update.as_ref()).await;
                        let _ = tx.send(Action::GoalFinished {
                            session_id,
                            update,
                            result,
                        });
                    });
                }
            },
            Action::GoalFinished {
                session_id,
                update,
                result,
            } => {
                self.goal_in_flight = false;
                if self.session_id == Some(*session_id) {
                    match (update, result) {
                        (None, Ok(Some(goal))) => self.chat.push_goal(goal),
                        _ => self.set_notice(goal_notice(update.as_ref(), result)),
                    }
                }
            }
            Action::Handoff(note) => self.hand_over(note),
            Action::HandoffFinished {
                session_id,
                note,
                result,
            } => follow_up = self.handed_over(*session_id, note, result),
            Action::LoadOlder(before) => self.load_older(*before),
            Action::OlderLoaded {
                session_id,
                before,
                result,
            } => self.older_loaded(*session_id, *before, result),
            Action::CompactSession => {
                let recovery = self.compacting_session.filter(|session_id| {
                    self.compact_refresh_required
                        && self.session_id == Some(*session_id)
                        && self.compact_binding_generation == self.session_binding_generation
                });
                if let Some(session_id) = recovery {
                    // Local busy may itself be stale because the reset stream
                    // lost TurnFinished. The daemon sync lease is authoritative.
                    self.begin_compact_reload(
                        session_id,
                        self.session_binding_generation,
                        "reloading synchronized session context…",
                    );
                } else if self.chat.is_busy() {
                    self.set_notice("wait for the active turn to finish before compacting".into());
                } else if self.opening == Opening::Asked {
                    // It would drop the answer that the opening waits for.
                    self.set_notice("wait for the chat to open before compacting".into());
                } else if self.compacting_session.is_some() {
                    self.set_notice("session compaction already in progress".into());
                } else if let Some(session_id) = self.session_id {
                    self.session_activity_probe_generation =
                        self.session_activity_probe_generation.wrapping_add(1);
                    self.sessions_requiring_sync.insert(session_id);
                    self.compacting_session = Some(session_id);
                    self.compact_refresh_required = false;
                    self.compact_request_in_flight = true;
                    self.compact_invalidation_pending = false;
                    self.compact_binding_generation = self.session_binding_generation;
                    self.compact_operation_generation =
                        self.compact_operation_generation.wrapping_add(1);
                    let binding_generation = self.compact_binding_generation;
                    let operation_generation = self.compact_operation_generation;
                    self.set_notice("compacting session context…".into());
                    let client = self.client.clone();
                    let tx = self.actions_tx.clone();
                    tokio::spawn(async move {
                        let _ = tx.send(Action::CompactFinished {
                            session_id,
                            binding_generation,
                            operation_generation,
                            result: client.compact_session(session_id).await,
                        });
                    });
                } else {
                    self.set_notice("nothing to compact — start or resume a session first".into());
                }
            }
            Action::CompactFinished {
                session_id,
                binding_generation,
                operation_generation,
                result,
            } => {
                if !self.compact_completion_matches(
                    *session_id,
                    *binding_generation,
                    *operation_generation,
                ) {
                    // A completion that no longer owns the active generation
                    // cannot clear a newer invalidation marker, even if its own
                    // precommit outcome was definitely unchanged.
                    self.sessions_requiring_sync.insert(*session_id);
                    return;
                }
                if self.session_id != Some(*session_id)
                    || self.session_binding_generation != *binding_generation
                {
                    self.clear_compact_hold();
                    return;
                }
                let follow_with_sync = self.compact_invalidation_pending;
                self.compact_request_in_flight = false;
                match result {
                    Ok(response) => {
                        // Without a summary this only says that there was nothing to do.
                        if response.elided_messages > 0 {
                            self.compact_notices.clone_from(&response.stderr);
                        }
                        let (installed, model_follow_up) =
                            match response.sync.as_ref().zip(response.fence.as_ref()) {
                                Some((snapshot, fence)) => self.install_synchronized_session(
                                    *session_id,
                                    *binding_generation,
                                    snapshot,
                                    fence,
                                    None,
                                    !follow_with_sync,
                                ),
                                None => (false, None),
                            };
                        if installed && follow_with_sync {
                            self.begin_compact_reload(
                                *session_id,
                                *binding_generation,
                                "compact committed · reconciling post-fence invalidation…",
                            );
                        } else if installed {
                            self.end_compact();
                            follow_up = model_follow_up
                                .or_else(|| self.chat.release_recovered_queued_prompt());
                            if response.elided_messages == 0 {
                                self.set_notice(
                                    "nothing to compact · recent context already protected".into(),
                                );
                            } else {
                                self.set_notice(format!(
                                    "context compacted · {} messages summarized · {} ms",
                                    response.elided_messages, response.wall_ms
                                ));
                            }
                        } else if follow_with_sync {
                            self.begin_compact_reload(
                                *session_id,
                                *binding_generation,
                                "compact response unusable · synchronizing authoritative context…",
                            );
                        } else {
                            self.compact_refresh_required = true;
                            self.set_notice(
                                "compact response lacked a usable sync fence · run /compact to refresh"
                                    .into(),
                            );
                        }
                    }
                    Err(error) => {
                        let message = errfmt::humanize(&error.message);
                        if follow_with_sync {
                            self.begin_compact_reload(
                                *session_id,
                                *binding_generation,
                                "compact invalidated · synchronizing authoritative context…",
                            );
                        } else if error.transcript_may_have_changed {
                            self.sessions_requiring_sync.insert(*session_id);
                            self.compact_refresh_required = true;
                            self.set_notice(format!(
                                "{message} · run /compact to retry the authoritative session sync"
                            ));
                        } else {
                            self.sessions_requiring_sync.remove(session_id);
                            self.clear_compact_hold();
                            self.set_notice(message);
                        }
                    }
                }
            }
            Action::CompactReloadFinished {
                session_id,
                binding_generation,
                operation_generation,
                result,
            } => {
                if !self.compact_completion_matches(
                    *session_id,
                    *binding_generation,
                    *operation_generation,
                ) {
                    self.sessions_requiring_sync.insert(*session_id);
                    return;
                }
                if self.session_id != Some(*session_id)
                    || self.session_binding_generation != *binding_generation
                {
                    self.clear_compact_hold();
                    return;
                }
                match result {
                    Ok(sync) => {
                        let (installed, model_follow_up) =
                            match sync.snapshot.as_ref().zip(sync.fence.as_ref()) {
                                Some((snapshot, fence)) => self.install_synchronized_session(
                                    *session_id,
                                    *binding_generation,
                                    snapshot,
                                    fence,
                                    sync.window.as_deref(),
                                    true,
                                ),
                                None => (false, None),
                            };
                        self.settle_opening();
                        if installed {
                            settle_interrupt_send_after_update = true;
                            self.end_compact();
                            follow_up = model_follow_up
                                .or_else(|| self.chat.release_recovered_queued_prompt());
                            self.set_notice("synchronized session context reloaded".into());
                        } else {
                            self.compact_refresh_required = true;
                            self.set_notice(
                                "session sync lacked a usable replay fence · run /compact to retry"
                                    .into(),
                            );
                        }
                    }
                    Err(error) => {
                        self.settle_opening();
                        self.compact_refresh_required = true;
                        let message = errfmt::humanize(&error.message);
                        self.set_notice(format!(
                            "{message} · run /compact to retry the authoritative session sync"
                        ));
                    }
                }
            }
            Action::InterruptTurn => {
                self.pending_interrupt_send = None;
                self.request_turn_interrupt();
            }
            Action::InterruptAndSend { prompt } => {
                if self.chat.is_busy() || self.active_request_id.is_some() || self.interrupt_pending
                {
                    self.pending_interrupt_send = Some(PendingInterruptSend {
                        prompt: prompt.clone(),
                        binding_generation: self.session_binding_generation,
                    });
                    self.request_turn_interrupt();
                } else {
                    follow_up = Some(self.chat.begin_interrupt_send_submission(prompt.clone()));
                }
            }
            Action::InterruptFinished(result) => match result {
                Ok(_) => {
                    self.set_notice("interrupt sent · waiting for cancellation".into());
                    if self.chat.is_busy() && tokio::runtime::Handle::try_current().is_ok() {
                        if let Some(session_id) = self.session_id {
                            self.spawn_session_activity_probe(
                                session_id,
                                self.session_binding_generation,
                                1_500,
                                false,
                                true,
                            );
                        }
                    }
                }
                Err(error) => {
                    let already_ended = error.contains("already terminal")
                        || error.contains("request not found")
                        || error.contains("no active request");
                    if already_ended {
                        self.active_request_id = None;
                        self.interrupt_pending = false;
                        if self.chat.is_busy() {
                            if let Some(session_id) = self.session_id {
                                if tokio::runtime::Handle::try_current().is_ok() {
                                    self.spawn_session_activity_probe(
                                        session_id,
                                        self.session_binding_generation,
                                        0,
                                        false,
                                        true,
                                    );
                                }
                            }
                            self.set_notice("turn already ended · syncing session".into());
                        } else {
                            self.set_notice("nothing is running".into());
                        }
                    } else {
                        self.pending_interrupt_send = None;
                        self.set_notice(errfmt::humanize(error));
                    }
                }
            },
            Action::SessionBound(id) => {
                if self
                    .pending_new_session
                    .as_ref()
                    .is_some_and(|pending| !pending.settled && pending.session_id.is_some())
                {
                    self.set_notice(
                        "wait for the active turn to settle before switching sessions".into(),
                    );
                    return;
                }
                self.bind_session(*id);
                self.attach_pending_new_session_binding(*id);
            }
            // Session hygiene: fold scoped agent events only into their bound
            // session. A superseded stream's last envelopes must not pollute
            // the current chat.
            Action::AgentEvent(evt) => {
                if let (Some(bound), Some(evt_sid)) = (self.session_id, evt.session_id()) {
                    if bound != evt_sid {
                        return;
                    }
                }
                // `/advisor off` is immediate from the operator's perspective.
                // A review spawned by an earlier turn can finish later; suppress
                // that stale card before child components paint it.
                if matches!(
                    evt.as_ref(),
                    AgentTurnEvent::Extension { extension, .. } if extension == "advisor"
                ) && matches!(&self.advisor_ctl, Some(control) if !control.enabled)
                {
                    return;
                }
                // Failover honesty (OCEAN-275): the daemon announces a reroute
                // on the stream; paint it in the status line too (the chat
                // says it in the transcript).
                if let AgentTurnEvent::ModelRerouted {
                    requested,
                    effective,
                    ..
                } = evt.as_ref()
                {
                    let msg = errfmt::humanize(&format!(
                        "{requested} unavailable - running on {effective}"
                    ));
                    self.set_notice(msg);
                }
                match evt.as_ref() {
                    AgentTurnEvent::TurnStarted { turn_id, .. } => {
                        self.in_flight_images.clear();
                        self.active_request_id = Some(turn_id.0);
                        if self.request_awaits_permission(turn_id.0) {
                            self.claim_permission_token(turn_id.0);
                        }
                        if self.pending_new_session.as_ref().is_some_and(|pending| {
                            pending.session_id == self.session_id
                                && pending.binding_generation == self.session_binding_generation
                        }) {
                            self.set_pending_new_session_request(turn_id.0);
                            self.start_pending_new_session_cancel(turn_id.0);
                        } else if self.interrupt_pending {
                            self.request_turn_interrupt();
                        }
                    }
                    AgentTurnEvent::TurnFinished {
                        turn_id,
                        stop_reason,
                        ..
                    } => {
                        if let Some(note) = turn_stop_note(stop_reason.as_deref()) {
                            self.set_notice(note.into());
                        }
                        settle_interrupt_send_after_update = true;
                        let matched_active_request = self.active_request_id == Some(turn_id.0);
                        if matched_active_request {
                            self.active_request_id = None;
                            self.pending_permission_submit = None;
                            self.interrupt_pending = false;
                        }
                        if let Some(pending) = self.pending_new_session.as_mut() {
                            if pending.session_id == self.session_id
                                && pending.binding_generation == self.session_binding_generation
                                && (pending.request_id == Some(turn_id.0)
                                    || (pending.request_id.is_none() && matched_active_request))
                            {
                                pending.request_id = Some(turn_id.0);
                                settle_new_session_after_update = true;
                            }
                        }
                    }
                    AgentTurnEvent::SessionConfigChanged {
                        session_id,
                        model,
                        provider,
                        config_revision,
                        ..
                    } => {
                        // Config changes have a dedicated scoped event and do
                        // not invalidate transcript history. Reflect remote (or
                        // our own in-flight) model pins without forcing a full
                        // session sync that could reject a queued follow-up.
                        let route = crate::shell::client::model_route_id(model, Some(provider));
                        self.observe_session_model_authority(*session_id, &route, *config_revision);
                    }
                    _ => {}
                }
            }
            Action::ClipboardImages(result) => match result {
                Ok(images) => {
                    self.pending_images.extend(images.iter().cloned());
                    self.set_notice(format!(
                        "image attached · {} queued for next turn",
                        self.pending_images.len()
                    ));
                }
                Err(error) => self.set_notice(error.clone()),
            },
            Action::DictationHoldPressed => {
                if self.space_hold.is_none()
                    && self.active_dictation_id.is_none()
                    && self.chat.can_start_dictation()
                {
                    self.next_dictation_id = self.next_dictation_id.wrapping_add(1).max(1);
                    self.space_hold = Some(SpaceHold {
                        id: self.next_dictation_id,
                        pressed_at: Instant::now(),
                        started: false,
                    });
                }
            }
            Action::DictationHoldActivated { id } => {
                if let Some(hold) = self.space_hold.as_mut().filter(|hold| hold.id == *id) {
                    if !hold.started {
                        hold.started = true;
                        follow_up = Some(Action::DictationStart {
                            id: *id,
                            toggle: false,
                        });
                    }
                }
            }
            Action::DictationHoldReleased => {
                if let Some(hold) = self.space_hold.take() {
                    follow_up = Some(if hold.started {
                        Action::DictationStop { id: hold.id }
                    } else {
                        Action::ComposerInsert(" ".into())
                    });
                }
            }
            Action::DictationToggle => {
                if let Some(id) = self.active_dictation_id {
                    follow_up = Some(
                        if self
                            .dictation_capture
                            .as_ref()
                            .is_some_and(|(capture_id, _)| *capture_id == id)
                        {
                            Action::DictationStop { id }
                        } else {
                            Action::DictationCancel { id }
                        },
                    );
                } else if self.chat.can_start_dictation() {
                    self.next_dictation_id = self.next_dictation_id.wrapping_add(1).max(1);
                    follow_up = Some(Action::DictationStart {
                        id: self.next_dictation_id,
                        toggle: true,
                    });
                }
            }
            Action::DictationStart { id, .. } => {
                if self.active_dictation_id.is_none() {
                    self.active_dictation_id = Some(*id);
                    if let Some(task) = self.dictation_task.take() {
                        task.abort();
                    }
                    match dictation::start(*id, self.actions_tx.clone()) {
                        Ok(capture) => self.dictation_capture = Some((*id, capture)),
                        Err(error) => {
                            follow_up = Some(Action::DictationCaptured {
                                id: *id,
                                audio: Err(error),
                            });
                        }
                    }
                }
            }
            Action::DictationStop { id } => {
                if self.active_dictation_id == Some(*id) {
                    if let Some((capture_id, capture)) = self.dictation_capture.as_mut() {
                        if *capture_id == *id {
                            capture.finish();
                        }
                    }
                }
            }
            Action::DictationCaptured { id, audio } => {
                if self.active_dictation_id == Some(*id) {
                    if self
                        .dictation_capture
                        .as_ref()
                        .is_some_and(|(capture_id, _)| capture_id == id)
                    {
                        self.dictation_capture.take();
                    }
                    match audio {
                        Ok(wav) => {
                            let client = self.client.clone();
                            let tx = self.actions_tx.clone();
                            let wav = wav.clone();
                            let id = *id;
                            self.dictation_task = Some(tokio::spawn(async move {
                                let transcript = client.transcribe_voice(wav).await;
                                let _ = tx.send(Action::DictationTranscribed { id, transcript });
                            }));
                        }
                        Err(error) => {
                            self.active_dictation_id = None;
                            // Local capture errors are already user-facing; humanize
                            // would truncate the fix hint and misread words like
                            // "unauthorized" as LLM credential errors.
                            self.set_notice(error.clone());
                        }
                    }
                }
            }
            Action::DictationTranscribed { id, transcript } => {
                if self.active_dictation_id == Some(*id) {
                    self.dictation_task.take();
                    self.active_dictation_id = None;
                    match transcript {
                        Ok(text) => {
                            let text = dictation_transcript_text(text);
                            if text.is_empty() {
                                self.set_notice("didn't catch that".into());
                                follow_up = Some(Action::DictationCancel { id: *id });
                            } else {
                                let toggle = self.chat.dictation_is_toggle();
                                let send = self.voice_send.sends(toggle);
                                follow_up = Some(Action::DictationInsert {
                                    id: *id,
                                    text,
                                    send,
                                });
                            }
                        }
                        Err(error) => {
                            // Local capture errors are already user-facing; humanize
                            // would truncate the fix hint and misread words like
                            // "unauthorized" as LLM credential errors.
                            self.set_notice(error.clone());
                        }
                    }
                }
            }
            Action::DictationCancel { id } => {
                if self.active_dictation_id == Some(*id) {
                    if let Some((_, mut capture)) = self.dictation_capture.take() {
                        capture.cancel();
                    }
                    if let Some(task) = self.dictation_task.take() {
                        task.abort();
                    }
                    self.space_hold = None;
                    self.active_dictation_id = None;
                }
            }
            Action::ProjectCommandsLoaded {
                workspace,
                generation,
                catalog,
            } => {
                if workspace == &self.workspace_root
                    && *generation == self.project_commands_generation
                {
                    self.chat.set_project_commands(catalog.clone());
                }
            }
            Action::SubmitPrompt {
                submission_id,
                prompt,
            }
            | Action::SubmitProjectCommand {
                submission_id,
                prompt,
                ..
            } => {
                let synchronization_pending = self.session_id.is_some_and(|session_id| {
                    self.compacting_session == Some(session_id)
                        || self.opening == Opening::Asked
                        || self.sessions_requiring_sync.contains(&session_id)
                        || self
                            .sessions_with_unknown_turn_outcome
                            .contains(&session_id)
                });
                if synchronization_pending {
                    self.set_notice("session synchronization is still in progress".into());
                    follow_up = Some(Action::TurnSendFailed {
                        submission_id: *submission_id,
                        prompt: prompt.clone(),
                        err: "session synchronization is still in progress".into(),
                    });
                } else {
                    let intent = match &action {
                        Action::SubmitProjectCommand { intent, .. } => Some(intent.clone()),
                        _ => None,
                    };
                    self.submit_turn(*submission_id, prompt.clone(), intent);
                }
            }
            Action::Steer { text } => match (self.session_id, self.active_request_id) {
                (Some(session_id), Some(expected_turn_id)) => {
                    let client = self.client.clone();
                    let tx = self.actions_tx.clone();
                    let binding_generation = self.session_binding_generation;
                    let turn_generation = self.chat.steer_turn_generation();
                    let text = text.clone();
                    tokio::spawn(async move {
                        let result = client
                            .steer_session(&session_id.to_string(), &text, Some(expected_turn_id))
                            .await;
                        let _ = tx.send(Action::SteerFinished {
                            session_id,
                            binding_generation,
                            turn_generation,
                            text,
                            result,
                        });
                    });
                }
                // Either the first turn is still minting its session or no
                // active turn id has been acknowledged/observed yet: queue as
                // a follow-up (or run immediately if idle) rather than sending
                // an unscoped steer that could land in a successor turn's inbox.
                _ => {
                    let turn_generation = self.chat.steer_turn_generation();
                    let (status, submit) = self.chat.apply_steer_result(
                        text.clone(),
                        &Err(SteerError::NoActiveTurn),
                        turn_generation,
                    );
                    self.set_notice(status);
                    follow_up = submit;
                }
            },
            Action::SteerFinished {
                session_id,
                binding_generation,
                turn_generation,
                text,
                result,
            } => {
                // A steer for a session this view no longer binds must not
                // touch the current transcript, queue, or composer.
                if self.session_id == Some(*session_id)
                    && self.session_binding_generation == *binding_generation
                {
                    let (status, submit) =
                        self.chat
                            .apply_steer_result(text.clone(), result, *turn_generation);
                    self.set_notice(status);
                    follow_up = submit;
                }
            }
            Action::OpenFile(path) => {
                self.editor.open(path.clone());
                self.center = Center::Editor;
                self.focus_to(Focus::Center);
            }
            Action::GitStatusLoaded { generation, status } => {
                self.git_status_in_flight = false;
                if *generation == self.git_status_generation {
                    self.git_status = status.clone();
                }
            }
            Action::ResumeSessionsLoaded {
                workspace_root,
                include_all,
                title_epoch,
                fell_back_global,
                hidden,
                sessions,
            } => {
                if *workspace_root == self.workspace_root && *include_all == self.resume_show_all {
                    self.resume_loading = false;
                    self.resume_fallback_global = *fell_back_global;
                    self.resume_hidden = *hidden;
                    if self.resume_open {
                        let mut sessions = sessions.clone();
                        let missing = self.reconcile_confirmed_titles(&mut sessions, *title_epoch);
                        self.resume_sessions = if self.resume_show_all {
                            crate::shell::sessions::group_sessions(sessions)
                        } else {
                            sessions
                        };
                        let visible = self.resume_filtered().len();
                        self.resume_sel = self.resume_sel.min(visible.saturating_sub(1));
                        if missing {
                            self.request_resume_sessions();
                        }
                    }
                }
            }
            Action::RefreshRailSessions => self.request_rail_sessions(),
            Action::RailSessionsLoaded {
                generation,
                title_epoch,
                sessions,
            } => {
                if *generation == self.rail_refresh_generation {
                    self.rail_loading = false;
                    let mut sessions = sessions.clone();
                    let _ = self.reconcile_confirmed_titles(&mut sessions, *title_epoch);
                    self.rail.replace_sessions(sessions);
                    if self.rail_dirty && self.show_sessions {
                        self.request_rail_sessions();
                    }
                }
            }
            Action::ResumeSession { id, cwd } => {
                self.pending_interrupt_send = None;
                if self
                    .pending_new_session
                    .as_ref()
                    .is_some_and(|pending| !pending.settled)
                {
                    self.set_notice(
                        "wait for the active turn to settle before switching sessions".into(),
                    );
                    return;
                }
                if !self.set_active_project(cwd.clone()) {
                    return;
                }
                self.show_session(*id);
                self.rail.live_id = Some(id.0.to_string());
                if self.compacting_session != Some(*id)
                    && !self.sessions_requiring_sync.contains(id)
                    && !self.sessions_with_unknown_turn_outcome.contains(id)
                {
                    self.spawn_session_activity_probe(
                        *id,
                        self.session_binding_generation,
                        0,
                        false,
                        false,
                    );
                }
                self.center = Center::Chat;
                self.focus_to(Focus::Center);
            }
            // `+ new` on a project header: fresh session, re-rooted to `cwd`.
            Action::NewSessionInProject { cwd } => {
                if !self.set_active_project(cwd.clone()) {
                    return;
                }
                if let Some(task) = self.stream_task.take() {
                    task.abort();
                }
                // Intentional unbind: no stream will reconnect, so a stale
                // degraded SSE reading must not persist forever.
                self.health.recover(HealthSource::Sse);
                self.session_binding_generation = self.session_binding_generation.wrapping_add(1);
                self.stream_generation = self.stream_generation.wrapping_add(1);
                self.session_id = None;
                self.opening = Opening::Done;
                self.active_request_id = None;
                self.pending_permission_submit = None;
                self.interrupt_pending = false;
                self.abort_model_config_task();
                self.pending_model_pin = None;
                self.model_config_generation = self.model_config_generation.wrapping_add(1);
                self.model_config_revision = None;
                self.authoritative_model = None;
                self.clear_compact_hold();
                self.chat.load_history(Vec::new()); // clear the transcript
                self.rail.live_id = None;
                self.center = Center::Chat;
                self.focus_to(Focus::Center);
            }
            Action::Navigate(nav) => match *nav {
                Nav::Sessions => {
                    self.set_sessions_visible(true);
                    self.focus_to(Focus::Sessions);
                }
                Nav::Files => {
                    self.right_rail_mode = RightRailMode::Files;
                    self.set_tree_visible_by_operator(true);
                    self.focus_to(Focus::Tree);
                }
                Nav::Flow => {
                    self.right_rail_mode = RightRailMode::Flow;
                    self.set_tree_visible_by_operator(true);
                    self.focus_to(Focus::Tree);
                }
                Nav::Graph => {
                    // Mirror the ⌃⌥5 toggle: off returns to editor (if tabs) else chat.
                    self.center = if self.center == Center::Graph {
                        if self.editor.has_tabs() {
                            Center::Editor
                        } else {
                            Center::Chat
                        }
                    } else {
                        Center::Graph
                    };
                    self.focus_to(Focus::Center);
                }
                Nav::Terminal => self.show_terminal(),
            },
            // `/board <room-key>` — open (or bare: re-enter) a room's board.
            Action::OpenBoard { room_key } => {
                match room_key.clone().or_else(|| self.last_board_room.clone()) {
                    Some(key) => self.open_board(key),
                    None => self.set_notice("usage: /board <room-key>".to_string()),
                }
            }
            // The board arrived: start the live tail strictly after the message
            // it reaches. The component takes the board via its own update.
            Action::BoardHydrated {
                generation,
                room_key,
                last_seq,
                ..
            } => {
                if *generation != self.board_generation || self.center != Center::Board {
                    return;
                }
                self.last_board_room = Some(room_key.clone());
                self.board_stream_task = Some(self.client.spawn_room_event_stream(
                    room_key.clone(),
                    *last_seq,
                    *generation,
                    self.actions_tx.clone(),
                ));
            }
            // Stale-generation board traffic (A→B→A room switch) is dropped at
            // the app boundary; current traffic falls through to the component.
            Action::BoardRoomMessage { generation, .. }
            | Action::BoardUnsent { generation, .. }
            | Action::BoardStreamGap { generation }
            | Action::BoardPostFinished { generation, .. } => {
                if *generation != self.board_generation {
                    return;
                }
            }
            // Card-op intent from the component: post the encoded envelope
            // through the room's existing message path. No local echo — the
            // SSE tail delivers the change back into the same fold.
            Action::BoardPostCard { body } => {
                let Some(room_key) = self.board.room_key().map(str::to_string) else {
                    self.set_notice("no board room is open".to_string());
                    return;
                };
                let generation = self.board_generation;
                let client = self.client.clone();
                let tx = self.actions_tx.clone();
                let body = body.clone();
                tokio::spawn(async move {
                    let result = async {
                        let owner = client.room_owner().await?;
                        client
                            .post_room_message(&room_key, &owner.participant_id, &body)
                            .await
                    }
                    .await;
                    let _ = tx.send(Action::BoardPostFinished { generation, result });
                });
            }
            Action::BoardSettleUnsent {
                client_event_id,
                settle,
            } => {
                let Some(room_key) = self.board.room_key().map(str::to_string) else {
                    return;
                };
                let client = self.client.clone();
                let tx = self.actions_tx.clone();
                let (id, settle) = (client_event_id.clone(), *settle);
                tokio::spawn(async move {
                    if let Err(error) = client.settle_unsent(&room_key, &id, settle).await {
                        let _ = tx.send(Action::Status(error));
                    }
                });
            }
            Action::BoardOpFailed {
                generation,
                message,
            } => {
                if *generation == self.board_generation {
                    // Stay honest: back to chat, board keeps its error state.
                    self.center = Center::Chat;
                    self.focus_to(Focus::Center);
                    self.set_notice(errfmt::humanize(message));
                }
            }
            // `/new`: drop the bound session (and its stream) so the next turn
            // mints a fresh one; the chat cleared its own transcript already.
            Action::NewSession => {
                self.pending_interrupt_send = None;
                let pending = self
                    .pending_new_session
                    .as_ref()
                    .filter(|pending| pending.settled)
                    .cloned();
                if let Some(cwd) = pending.as_ref().and_then(|pending| pending.cwd.clone()) {
                    // The old turn is settled now. If editor state refuses
                    // the requested project switch, still honor `/new` in the
                    // current project so the settled chat cannot stay busy.
                    let _ = self.set_active_project(cwd);
                }
                if pending.is_some() {
                    self.pending_new_session = None;
                }
                if let Some(task) = self.stream_task.take() {
                    task.abort();
                }
                // Intentional unbind: no stream will reconnect, so a stale
                // degraded SSE reading must not persist forever.
                self.health.recover(HealthSource::Sse);
                self.session_binding_generation = self.session_binding_generation.wrapping_add(1);
                self.stream_generation = self.stream_generation.wrapping_add(1);
                self.session_id = None;
                self.opening = Opening::Done;
                self.active_request_id = None;
                self.pending_permission_submit = None;
                self.interrupt_pending = false;
                self.abort_model_config_task();
                self.pending_model_pin = None;
                self.model_config_generation = self.model_config_generation.wrapping_add(1);
                self.model_config_revision = None;
                self.authoritative_model = None;
                self.clear_compact_hold();
                self.center = Center::Chat;
                self.focus_to(Focus::Center);
            }
            // `/web` / `/desk`: hand the bound session to a sibling surface —
            // the exact same chat, addressed by session id. The desktop app
            // registers the `ocean://` scheme with the OS (its window comes
            // forward and switches sessions); the web PWA reads `?session=<id>`
            // at boot. Nothing bound yet → an honest notice instead of
            // opening a surface on an empty chat.
            Action::OpenInSurface(target) => match self.session_id {
                Some(id) => {
                    let url = surface_handoff_url(*target, id);
                    let label = match target {
                        SurfaceTarget::Web => "web surface",
                        SurfaceTarget::Desktop => "desktop app",
                    };
                    if open::that(&url).is_ok() {
                        self.set_notice(format!("opened this chat in the {label}"));
                    } else {
                        self.set_notice(format!("could not open the {label} — visit {url}"));
                    }
                }
                None => self.set_notice("no session yet — send a message first".into()),
            },
            Action::BeamSession => follow_up = self.beam(published_surface()),
            // `/model <id>`: update immediately, then pin the selection through
            // daemon session-config authority. An active turn owns the session
            // lease, so the latest generation waits through that expected 409
            // instead of snapping the picker back to the old model.
            Action::SetModel(id) => {
                let normalized = if self.models_current.contains('/')
                    || self
                        .models_picker
                        .iter()
                        .chain(&self.models_routes)
                        .any(|entry| entry.id.contains('/'))
                {
                    crate::shell::client::model_route_id(id, None)
                } else {
                    id.clone()
                };
                let id = &normalized;
                self.model_override = Some(id.clone());
                self.model_config_generation = self.model_config_generation.wrapping_add(1);
                if self.chat.waits_for().is_some() {
                    self.wait_action(&provider_wait::WaitAction::Start(Some(id.clone())));
                }
                if let Some(session_id) = self.session_id {
                    let queue_pause_generation = self.chat.pause_queued_prompts_for_model();
                    let generation = self.model_config_generation;
                    self.pending_model_pin = Some(PendingModelPin {
                        session_id: Some(session_id),
                        model: id.clone(),
                        generation,
                        queue_pause_generation,
                    });
                    let save_already_running =
                        self.model_config_task.as_ref().is_some_and(|task| {
                            task.session_id == session_id && task.kind == ModelConfigTaskKind::Save
                        });
                    if !save_already_running {
                        self.abort_model_config_task();
                        self.start_session_model_save(
                            session_id,
                            id.clone(),
                            generation,
                            queue_pause_generation,
                        );
                    }
                    self.set_notice(if self.chat.is_busy() {
                        format!("model queued · {id} · waiting for current turn")
                    } else if save_already_running {
                        format!("model queued · {id} · waiting for prior save")
                    } else {
                        format!("saving model · {id}")
                    });
                } else if self.chat.is_busy() {
                    // A choice made while first-session creation is already
                    // running needs a post-bind pin and therefore owns a real
                    // queue barrier.
                    let queue_pause_generation = self.chat.pause_queued_prompts_for_model();
                    self.pending_model_pin = Some(PendingModelPin {
                        session_id: None,
                        model: id.clone(),
                        generation: self.model_config_generation,
                        queue_pause_generation,
                    });
                    self.set_notice(format!("model queued · {id} · waiting for new session"));
                } else {
                    // No session or RPC exists yet. The selected model is carried
                    // by first-session creation itself, so installing a save-owned
                    // barrier here would deadlock that very first prompt.
                    self.pending_model_pin = None;
                    self.set_notice(format!("model selected · {id} · next session"));
                }
            }
            Action::FinalizeObservedModelPin {
                session_id,
                model,
                config_revision,
                queue_pause_generation,
            } => {
                if self.session_id != Some(*session_id) {
                    return;
                }
                if self.model_authority_matches(model, *config_revision) {
                    self.model_override = Some(model.clone());
                    follow_up = self
                        .chat
                        .release_model_queued_prompt(*queue_pause_generation);
                    let paused = self.chat.paused_queued_prompt_count();
                    self.set_notice(if paused > 0 {
                        format!(
                            "model pinned · {model} · {paused} queued message(s) remain paused · Enter runs next"
                        )
                    } else {
                        format!("model pinned · {model}")
                    });
                } else {
                    self.chat.fail_model_queued_prompt(*queue_pause_generation);
                    if let Some(authoritative) = self.authoritative_model.clone() {
                        self.model_override = Some(authoritative.clone());
                        self.set_notice(format!(
                            "model selection superseded · current model {authoritative} · queued messages remain paused · Enter runs next"
                        ));
                    } else {
                        self.set_notice(
                            "model selection superseded · queued messages remain paused · Enter runs next"
                                .into(),
                        );
                    }
                }
            }
            Action::SessionModelResolved {
                session_id,
                generation,
                requested,
                result,
            } => {
                let kind = if requested.is_some() {
                    ModelConfigTaskKind::Save
                } else {
                    ModelConfigTaskKind::Load
                };
                if !self.model_task_matches(*session_id, *generation, kind) {
                    return;
                }
                let queue_pause_generation = self
                    .model_config_task
                    .as_ref()
                    .and_then(|task| task.queue_pause_generation);
                self.model_config_task.take();
                if self.session_id != Some(*session_id) {
                    return;
                }

                if let Some(requested) = requested {
                    if self.model_config_generation != *generation {
                        if let Some(latest) =
                            self.pending_model_pin_for_session(*session_id).cloned()
                        {
                            self.start_session_model_save(
                                *session_id,
                                latest.model,
                                self.model_config_generation,
                                latest.queue_pause_generation,
                            );
                        }
                        return;
                    }
                    match result {
                        Ok(config) if config.session_id == *session_id => {
                            self.apply_authoritative_session_model(
                                *session_id,
                                &config.model,
                                config.config_revision,
                            );
                            let response_is_latest =
                                crate::shell::client::model_routes_match(&config.model, requested)
                                    && self.model_authority_matches(
                                        &config.model,
                                        config.config_revision,
                                    );
                            if self.pending_model_for_session(*session_id) == Some(requested) {
                                self.pending_model_pin = None;
                            }
                            if response_is_latest {
                                self.model_override = Some(config.model.clone());
                                follow_up = queue_pause_generation.and_then(|generation| {
                                    self.chat.release_model_queued_prompt(generation)
                                });
                                let paused = self.chat.paused_queued_prompt_count();
                                self.set_notice(if paused > 0 {
                                    format!(
                                        "model pinned · {} · {paused} queued message(s) remain paused · Enter runs next",
                                        config.model
                                    )
                                } else {
                                    format!("model pinned · {}", config.model)
                                });
                            } else {
                                if let Some(generation) = queue_pause_generation {
                                    self.chat.fail_model_queued_prompt(generation);
                                }
                                if let Some(authoritative) = self.authoritative_model.clone() {
                                    self.model_override = Some(authoritative.clone());
                                    self.set_notice(format!(
                                        "model selection superseded · current model {authoritative} · queued messages remain paused"
                                    ));
                                } else {
                                    self.set_notice(
                                        "model selection superseded · queued messages remain paused"
                                            .into(),
                                    );
                                }
                            }
                        }
                        Ok(_) => {
                            self.set_notice(
                                "model save returned the wrong session · verifying authority"
                                    .into(),
                            );
                            self.reconcile_session_model_after_save_error(
                                *session_id,
                                requested.clone(),
                            );
                        }
                        Err(error) => {
                            self.set_notice(format!(
                                "model save acknowledgement failed · {error} · verifying authority"
                            ));
                            self.reconcile_session_model_after_save_error(
                                *session_id,
                                requested.clone(),
                            );
                        }
                    }
                } else if self.model_config_generation == *generation {
                    match result {
                        Ok(config) if config.session_id == *session_id => {
                            let applied = self.apply_authoritative_session_model(
                                *session_id,
                                &config.model,
                                config.config_revision,
                            );
                            if let Some(pending) =
                                self.pending_model_pin_for_session(*session_id).cloned()
                            {
                                if applied
                                    && self.model_authority_matches(
                                        &pending.model,
                                        config.config_revision,
                                    )
                                {
                                    if let Some(queue_generation) = self.retire_matching_model_pin(
                                        *session_id,
                                        &pending.model,
                                        config.config_revision,
                                        true,
                                    ) {
                                        follow_up =
                                            self.chat.release_model_queued_prompt(queue_generation);
                                        self.set_notice(format!(
                                            "model pinned · {}",
                                            pending.model
                                        ));
                                    }
                                } else if self.fail_pending_model_pin(*session_id) {
                                    self.set_notice(format!(
                                        "model save failed · current model {} · queued messages remain paused · Enter runs next",
                                        config.model
                                    ));
                                }
                            }
                        }
                        Ok(_) => {
                            if self.fail_pending_model_pin(*session_id) {
                                self.set_notice(
                                    "model verification returned the wrong session · queued messages remain paused"
                                        .into(),
                                );
                            } else {
                                self.set_notice("model load returned the wrong session".into());
                            }
                        }
                        Err(error) => {
                            if self.fail_pending_model_pin(*session_id) {
                                self.set_notice(format!(
                                    "model verification failed · {error} · queued messages remain paused"
                                ));
                            } else {
                                self.set_notice(format!("model load failed · {error}"));
                            }
                        }
                    }
                }
            }
            // `/thinking <level>`: remember the override for subsequent turns.
            // `default` clears the per-turn override so the daemon's global
            // setting is in force again.
            Action::SetThinking(level) => {
                self.thinking_override = *level;
                self.set_notice(format!("thinking \u{2192} {}", thinking_label(*level)));
            }
            // `/models`: open the picker and fetch the live registry (with
            // readiness) off-thread — the overlay shows "loading…" until
            // ModelsLoaded lands.
            Action::OpenModels => {
                if !self.models_open {
                    self.models_show_all = false;
                    self.models_entries.clear();
                    self.models_pull_peers = None;
                    self.models_thinking_override = Some(self.thinking_override);
                }
                self.models_open = true;
                self.models_load_confirm = None;
                self.models_load_notice = None;
                self.models_loading = true;
                self.models_hit.clear();
                let client = self.client.clone();
                let tx = self.actions_tx.clone();
                tokio::spawn(async move {
                    match client.models_with_pull_peers().await {
                        Ok(r) => {
                            let _ = tx.send(Action::ModelsLoaded(r));
                        }
                        Err(e) => {
                            let _ = tx.send(Action::ModelsFetchFailed(e));
                        }
                    }
                });
            }
            Action::ModelsLoaded(response) => {
                self.models_loading = false;
                self.models_update_loads(response.clone());
                // If the advisor picker is what triggered this fetch, seat its
                // cursor on the model it's currently set to.
                if self.advisor_open {
                    self.seat_advisor_cursor();
                }
            }
            Action::ModelsFetchFailed(error) => {
                self.models_loading = false;
                self.models_load_notice = Some(error.clone());
            }
            Action::ModelPullProgress(job, text) => {
                self.models_pull_job = Some(*job);
                self.models_pull_text = Some(text.clone());
            }
            Action::ModelPullFinished { notice, catalog } => {
                self.models_pull_running = false;
                self.models_pull_job = None;
                self.models_pull_text = notice.clone();
                if let Some(catalog) = catalog {
                    self.models_update_loads(catalog.clone());
                }
            }
            Action::ModelLoadStarted { route, result } => match result {
                Ok(()) => {
                    let now = Instant::now();
                    if !self.models_preloads.values().any(Option::is_some) {
                        self.models_next_poll = now + Duration::from_secs(3);
                    }
                    self.models_preloads
                        .insert(route.clone(), Some(now + Duration::from_secs(180)));
                }
                Err(error) => {
                    self.models_preloads.remove(route);
                    self.models_load_notice = Some(error.clone());
                }
            },
            Action::ModelLoadPolled(result) => {
                self.models_polling = false;
                if let Ok(response) = result {
                    self.models_update_loads(response.clone());
                }
            }
            // `/advisor`: open the per-session advisor picker over the live
            // registry (reuses the models fetch). Overlay = an "off" row + the
            // ready models; the pick rides subsequent turns as `advisor_ctl`.
            Action::OpenAdvisor => {
                self.advisor_open = true;
                self.advisor_hit.clear();
                if self.models_picker.is_empty() {
                    self.models_loading = true;
                    let client = self.client.clone();
                    let tx = self.actions_tx.clone();
                    tokio::spawn(async move {
                        match client.models().await {
                            Ok(r) => {
                                let _ = tx.send(Action::ModelsLoaded(r));
                            }
                            Err(e) => {
                                let _ = tx.send(Action::Error(format!("models: {e}")));
                            }
                        }
                    });
                } else {
                    self.seat_advisor_cursor();
                }
            }
            // `/memory`: open the retained-memory browser and fetch the store
            // off-thread (read-only). Overlay shows "loading…" until it lands.
            Action::OpenResume => self.open_resume_picker(),
            Action::Rewind(action) => self.rewind_action(action),
            Action::ProviderWait(action) => self.wait_action(action),
            Action::Connect(action) => self.connect_action(action),
            Action::Devices(action) => self.devices_action(action),
            Action::Logout(action) => self.logout_action(action),
            Action::OpenMemory => {
                self.memory_open = true;
                self.memory_loading = true;
                self.memory_query.clear();
                self.memory_sel = 0;
                let client = self.client.clone();
                let tx = self.actions_tx.clone();
                tokio::spawn(async move {
                    match client.memory().await {
                        Ok(r) => {
                            let _ = tx.send(Action::MemoryLoaded {
                                entries: r.memories,
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(Action::Error(format!("memory: {e}")));
                        }
                    }
                });
            }
            Action::MemoryLoaded { entries } => {
                self.memory_loading = false;
                self.memory_entries = entries.clone();
                self.memory_sel = 0;
            }
            Action::Inspect(topic) => self.open_inspect(*topic),
            Action::StopJobs(number) => match self.session_id {
                None => self.set_notice("nothing is running".into()),
                Some(session_id) => {
                    let (client, tx) = (self.client.clone(), self.actions_tx.clone());
                    let number = *number;
                    tokio::spawn(async move {
                        let said = client.stop_jobs(session_id, number).await;
                        let _ = tx.send(Action::Status(said.unwrap_or_else(|error| error)));
                    });
                }
            },
            Action::Mcp(line) => self.run_mcp(line.clone()),
            Action::InspectLoaded { request, answer } => {
                if let Some(panel) = &mut self.inspect {
                    panel.answered(*request, answer);
                }
            }
            // `/image [path]`: open the full-screen viewer. Resolve a relative
            // path against the active workspace; a missing file surfaces in the
            // status line instead of a blank viewer.
            Action::ViewImage(raw) => {
                let p = PathBuf::from(raw);
                let root = std::fs::canonicalize(&self.workspace_root).ok();
                let candidate = std::fs::canonicalize(if p.is_absolute() {
                    p
                } else {
                    PathBuf::from(&self.workspace_root).join(p)
                })
                .ok();
                let preview = root
                    .as_ref()
                    .zip(candidate.as_ref())
                    .and_then(|(root, path)| {
                        path.starts_with(root)
                            .then(|| kitty::normalize_to_png(path, root))
                            .flatten()
                    });
                if let Some(preview) = preview {
                    self.image_view = Some(preview);
                } else {
                    self.set_notice(
                        "image preview requires a bounded PNG inside the workspace".to_string(),
                    );
                }
            }
            // `/cd [path]`: switch the workspace at runtime instead of
            // restarting the TUI somewhere else. Bare `/cd` answers with the
            // current root; a bad path reports why in the status line and
            // leaves the workbench where it was.
            Action::SwitchProject(raw) => {
                let raw = raw.trim();
                if raw.is_empty() {
                    self.set_notice(format!("workspace: {}", self.workspace_root));
                } else {
                    match Self::resolve_project_path(raw, Path::new(&self.workspace_root)) {
                        Ok(dir) => {
                            if dir.to_string_lossy() == self.workspace_root {
                                self.set_notice(format!("already in {}", dir.display()));
                            } else {
                                self.set_notice(format!("workspace → {}", dir.display()));
                                self.set_active_project(dir);
                            }
                        }
                        Err(why) => self.set_notice(why),
                    }
                }
            }
            // `/login [claude|codex|chatgpt] [label]`: run OAuth off-thread
            // (begin → browser → token exchange → persist) so the TUI never
            // blocks on the callback server or browser/OS integration. A second
            // `/login` while one is already running is rejected with a busy
            // status instead of racing a second callback server.
            Action::Login(target) => {
                if self.login_in_flight {
                    self.set_notice("login already in progress".into());
                } else {
                    self.login_in_flight = true;
                    let tx = self.actions_tx.clone();
                    let (provider, account) = match target {
                        LoginTarget::Claude(account) => {
                            (ocean_oauth::OAuthProvider::Claude, account.clone())
                        }
                        LoginTarget::Codex(account) => {
                            (ocean_oauth::OAuthProvider::Codex, account.clone())
                        }
                        LoginTarget::ChatGptPlan(account) => {
                            (ocean_oauth::OAuthProvider::ChatGptPlan, account.clone())
                        }
                    };
                    tokio::spawn(async move {
                        let label = provider.label();
                        let session = ocean_oauth::begin(provider, account.as_deref(), None);
                        let session = match session.await {
                            Ok(s) => s,
                            Err(e) => {
                                let _ = tx
                                    .send(Action::LoginDone(format!("{label} login failed: {e}")));
                                return;
                            }
                        };
                        let _ = tx.send(Action::Status(format!(
                            "{label} login: complete auth in your browser (or open {})",
                            session.launch_url
                        )));
                        if open::that(&session.authorize_url).is_err() {
                            let _ = tx.send(Action::Status(format!(
                                "browser did not open — visit {}",
                                session.launch_url
                            )));
                        }
                        let msg = match session.finish().await {
                            Ok(outcome) => {
                                // Measure remaining TTL from when the token was
                                // actually issued (after browser auth), not from
                                // before finish() — else the auth duration is
                                // counted as still-valid time.
                                let now_ms = chrono::Utc::now().timestamp_millis();
                                let h = ((outcome.expires_ms - now_ms) / 3_600_000).max(0);
                                let saved = account
                                    .as_deref()
                                    .map(|account| format!("backup account {account}"))
                                    .unwrap_or_else(|| "main account".into());
                                format!("{label} login complete — {saved} saved (expires in ~{h}h); providers refresh automatically")
                            }
                            Err(e) => format!("{label} login failed: {e}"),
                        };
                        let _ = tx.send(Action::LoginDone(msg));
                    });
                }
            }
            // `/login` finished (success or failure): the spawned flow emits
            // `LoginDone` carrying the final message. Lands it in the status
            // line and clears the `login_in_flight` guard for the next attempt.
            Action::LoginDone(msg) => {
                self.set_notice(msg.clone());
                self.login_in_flight = false;
                // Auth-state changed — refresh the welcome provider line so the
                // chat empty-state immediately reflects the new credentials.
                self.refresh_welcome_provider_line();
            }
            // `/settings`: open the modal settings overlay. Mutually exclusive
            // with the providers popup — opening one closes the other.
            Action::OpenSettings => {
                self.providers_open = false;
                self.permissions_open = false;
                self.settings_open = true;
                self.settings_sel = 0;
            }
            // `/permissions`: fetch the daemon-owned effective mode before
            // showing a selected row. The app never invents local authority.
            Action::OpenPermissions => {
                self.settings_open = false;
                self.providers_open = false;
                self.permissions_open = true;
                self.permissions_loading = true;
                self.permissions_saving = false;
                self.permissions_hit.clear();
                let client = self.client.clone();
                let tx = self.actions_tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(Action::PermissionSettingsLoaded(
                        client.permission_settings().await,
                    ));
                });
            }
            Action::PermissionSettingsLoaded(result) => {
                self.permissions_loading = false;
                match result {
                    Ok(settings) => self.accept_permission_settings(settings),
                    Err(error) => self.set_notice(format!("permissions: {error}")),
                }
            }
            Action::PermissionModeSaved(result) => {
                self.permissions_saving = false;
                match result {
                    Ok(settings) => {
                        self.accept_permission_settings(settings);
                        self.permissions_open = false;
                        let effective = permission_mode_label(settings.effective);
                        if settings.env_override.is_some() {
                            let saved = settings
                                .persisted
                                .map(permission_mode_label)
                                .unwrap_or(effective);
                            self.set_notice(format!(
                                "saved {saved}; OCEAN_YOLO keeps {effective} effective"
                            ));
                        } else {
                            self.set_notice(format!("permissions: {effective}"));
                        }
                        // A turn that was already waiting captured its prior
                        // policy. Once the daemon confirms skip-all is truly
                        // effective, release this submitter's pending calls with
                        // their normal decision tokens instead of leaving the
                        // TUI wedged until an extra Ctrl-Y.
                        if settings.effective == PermissionMode::SkipAll {
                            for (permission_id, pending) in &self.pending_permissions {
                                self.skip_all_requests.insert(pending.request_id);
                                self.skip_permission(*permission_id, *pending);
                            }
                        } else {
                            self.skip_all_requests.clear();
                        }
                    }
                    Err(error) => self.set_notice(format!("permissions: {error}")),
                }
            }
            // `/providers` (or bare `/login`): open the provider auth popup.
            // Builds the status rows fresh from the auth file + process env so
            // the list reflects the live state every time it's opened.
            Action::OpenProviders => {
                self.settings_open = false;
                self.permissions_open = false;
                self.providers_open = true;
                self.providers_sel = 0;
                self.providers_mode = ProvidersMode::List;
                self.providers_rows = Self::build_provider_rows();
            }
            // `/copy`: hand the last reply to the system clipboard via pbcopy.
            Action::CopyToClipboard(text) => {
                let text = text.clone();
                let tx = self.actions_tx.clone();
                tokio::spawn(async move {
                    let msg = match copy_to_clipboard(&text) {
                        Ok(()) => "copied to clipboard".to_string(),
                        Err(e) => format!("copy failed: {e}"),
                    };
                    let _ = tx.send(Action::Status(msg));
                });
            }
            Action::PendingPermissions(permissions) => {
                let pending: HashSet<_> = permissions.iter().map(|p| p.permission_id).collect();
                self.pending_permissions
                    .retain(|id, _| pending.contains(id));
                self.prune_deferred_permission_decisions();
                for permission in permissions {
                    self.track_permission(
                        permission.permission_id,
                        permission.request_id,
                        permission.person_required,
                    );
                }
            }
            Action::OceanEvent(env) => match &env.event {
                ocean_core::OceanEvent::PermissionRequest {
                    person_required, ..
                } => {
                    // Gate both App tracking and the downstream chat update.
                    if !envelope_matches_session(env, self.session_id) {
                        return;
                    }
                    if let (Some(rid), Some(pid)) = (env.request_id, env.permission_id) {
                        self.track_permission(pid, rid, *person_required);
                    }
                }
                ocean_core::OceanEvent::PermissionDecision { .. } => {
                    if let Some(pid) = env.permission_id {
                        self.pending_permissions.remove(&pid);
                        self.prune_deferred_permission_decisions();
                    }
                }
                ocean_core::OceanEvent::TurnFinished { .. }
                | ocean_core::OceanEvent::Cancelled { .. }
                | ocean_core::OceanEvent::Error { .. } => {
                    if let Some(request_id) = env.request_id {
                        self.skip_all_requests.remove(&request_id);
                        self.decision_tokens.remove(&request_id);
                        self.chat.turn_folders.remove(&request_id);
                        self.pending_permissions
                            .retain(|_, pending| pending.request_id != request_id);
                        self.prune_deferred_permission_decisions();
                    }
                }
                ocean_core::OceanEvent::DeviceChange { .. } => {
                    self.connect_look_now();
                    self.devices_look_now();
                }
                _ => {}
            },
            Action::CallSomebody {
                permission_id,
                call,
            } => self.ring(*permission_id, call),
            Action::PermissionDecided {
                permission_id,
                decision,
                by_person,
            } => {
                if *by_person {
                    // It can still say that the call has to be read first.
                    self.status.clear();
                }
                let Some(pending) = self.pending_permissions.get(permission_id) else {
                    return;
                };
                let token = self.decision_tokens.get(&pending.request_id).cloned();
                if token.is_none() {
                    if let Some(submit) = self.pending_permission_submit.as_mut() {
                        submit.decisions.insert(*permission_id, action.clone());
                        return;
                    }
                }
                let client = self.client.clone();
                let tx = self.actions_tx.clone();
                let (pid, decision, by_person) = (*permission_id, decision.clone(), *by_person);
                tokio::spawn(async move {
                    if let Err(e) = client
                        .permission_decision(pid, decision, by_person, token)
                        .await
                    {
                        let _ = tx.send(Action::Error(format!("decision: {e}")));
                    }
                });
            }
            Action::ComponentAnswer {
                component_id,
                answer,
            } => {
                let component_id = component_id.clone();
                let answer = answer.clone();
                if let Some(session_id) = self.session_id {
                    let client = self.client.clone();
                    let tx = self.actions_tx.clone();
                    tokio::spawn(async move {
                        let result = client
                            .post_component_answer(session_id, &component_id, &answer)
                            .await;
                        let _ = tx.send(Action::ComponentAnswerResult {
                            component_id,
                            answer,
                            result,
                        });
                    });
                } else {
                    let err = "no bound session";
                    self.set_notice(errfmt::humanize(&format!("{}: {err}", answer.kind())));
                    let _ = self.actions_tx.send(Action::ComponentAnswerResult {
                        component_id,
                        answer,
                        result: Err(err.to_string()),
                    });
                }
            }
            Action::ComponentAnswerResult {
                answer,
                result: Err(err),
                ..
            } => {
                self.set_notice(errfmt::humanize(&format!("{}: {err}", answer.kind())));
            }
            _ => {}
        }
        // Project lifecycle only after the app has filtered stale session
        // events and applied the same authoritative transition the UI uses.
        // A finish from the previously resumed turn cannot idle Herdr while a
        // different tagged submission is still awaiting/holding admission.
        let herdr_event_is_current = match &action {
            Action::AgentEvent(event) => match event.as_ref() {
                AgentTurnEvent::TurnFinished { turn_id, .. } => {
                    self.chat.turn_finished_resolves_activity(*turn_id)
                }
                _ => true,
            },
            _ => true,
        };
        if herdr_event_is_current {
            self.herdr.observe(&action, self.session_id);
        }
        let chat_follow_up = self.chat.update(&action);
        if settle_new_session_after_update {
            if let Some(pending) = self.pending_new_session.as_mut() {
                pending.settled = true;
                follow_up = Some(Action::NewSession);
            }
        }
        // A terminal event for an adopted/pre-ACK turn may have no request id
        // App can correlate. Once Chat proves there is no active turn left,
        // retire the armed stop. While a newer submission is still busy, keep
        // the intent: an unrelated older TurnFinished must not disarm it.
        if self.interrupt_pending && !self.chat.is_busy() {
            self.interrupt_pending = false;
        }
        if !settle_new_session_after_update
            && settle_interrupt_send_after_update
            && !self.chat.is_busy()
        {
            if let Some(pending) = self.pending_interrupt_send.take() {
                if pending.binding_generation == self.session_binding_generation {
                    follow_up = Some(self.chat.begin_interrupt_send_submission(pending.prompt));
                }
            }
        }
        if !settle_new_session_after_update {
            if let Some(next) = chat_follow_up {
                self.dispatch(next);
            }
        }
        if self.center != Center::Board {
            if let Some(task) = self.board_stream_task.take() {
                task.abort();
            }
        }
        if let Some(next) = self.board.update(&action) {
            self.dispatch(next);
        }
        if let Some(next) = self.tray.update(&action) {
            self.dispatch(next);
        }
        if let Some(next) = self.usage.update(&action) {
            self.dispatch(next);
        }
        // Session components reveal the mutable rail as Usage only when it was
        // hidden. A visible Files/Workflow/Usage choice belongs to the operator
        // and incoming lifecycle events must not replace it.
        if !self.tree_auto_reveal_suppressed
            && !tray_was_visible
            && self.tray.is_visible()
            && !self.show_tree
        {
            self.right_rail_mode = RightRailMode::Usage;
            self.show_tree = true;
            self.apply_focus();
        }
        if !settle_new_session_after_update {
            self.kick_pending_new_session_reconciliation();
        }
        if let Some(next) = follow_up {
            self.dispatch(next);
        }
        if !self.should_quit {
            self.sync_resume();
        }
    }

    fn focus_to(&mut self, focus: Focus) {
        // Leaving the terminal clears the double-Esc latch so it can't fire on a
        // later re-entry.
        if focus != Focus::Term {
            self.esc_armed = false;
        }
        self.focus = focus;
        self.apply_focus();
    }

    fn abort_model_config_task(&mut self) {
        if let Some(task) = self.model_config_task.take() {
            task.handle.abort();
        }
    }

    fn model_task_matches(
        &self,
        session_id: AgentSessionId,
        generation: u64,
        kind: ModelConfigTaskKind,
    ) -> bool {
        self.model_config_task.as_ref().is_some_and(|task| {
            task.session_id == session_id && task.generation == generation && task.kind == kind
        })
    }

    fn pending_model_pin_for_session(
        &self,
        session_id: AgentSessionId,
    ) -> Option<&PendingModelPin> {
        self.pending_model_pin.as_ref().filter(|pending| {
            pending.session_id.is_none() || pending.session_id == Some(session_id)
        })
    }

    fn pending_model_for_session(&self, session_id: AgentSessionId) -> Option<&str> {
        self.pending_model_pin_for_session(session_id)
            .map(|pending| pending.model.as_str())
    }

    fn apply_confirmed_session_title(&mut self, session_id: AgentSessionId, title: &str) {
        let id = session_id.to_string();
        self.session_title_epoch = self.session_title_epoch.wrapping_add(1);
        self.confirmed_session_titles
            .insert(id.clone(), (self.session_title_epoch, title.to_string()));
        for session in &mut self.resume_sessions {
            if session.id == id {
                session.title = title.to_string();
            }
        }
        if !self.rail.set_session_title(&id, title) && self.show_sessions {
            self.request_rail_sessions();
        }
    }

    fn reconcile_confirmed_titles(
        &self,
        sessions: &mut [crate::shell::sessions::Session],
        scan_epoch: u64,
    ) -> bool {
        if scan_epoch == self.session_title_epoch {
            return false;
        }
        for s in sessions.iter_mut() {
            if let Some((e, title)) = self.confirmed_session_titles.get(&s.id) {
                if *e > scan_epoch {
                    s.title.clone_from(title);
                }
            }
        }
        self.confirmed_session_titles
            .iter()
            .any(|(id, (e, _))| *e > scan_epoch && !sessions.iter().any(|s| s.id == *id))
    }

    fn set_sessions_visible(&mut self, visible: bool) {
        self.show_sessions = visible;
        if visible {
            self.request_rail_sessions();
        }
    }

    fn request_rail_sessions(&mut self) {
        if self.rail_loading {
            self.rail_dirty = true;
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        self.rail_loading = true;
        self.rail_dirty = false;
        self.rail_refresh_generation = self.rail_refresh_generation.wrapping_add(1);
        let generation = self.rail_refresh_generation;
        let title_epoch = self.session_title_epoch;
        let root = self.rail.root().to_path_buf();
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        handle.spawn(async move {
            let found = crate::shell::sessions::discover_for_resume(&client, &root, false).await;
            let _ = tx.send(Action::RailSessionsLoaded {
                generation,
                title_epoch,
                sessions: if found.fell_back_global {
                    Vec::new()
                } else {
                    found.sessions
                },
            });
        });
    }

    fn start_session_title_save(&self, session_id: AgentSessionId, generation: u64, title: String) {
        let (client, tx, wait_tx) = (
            self.client.clone(),
            self.actions_tx.clone(),
            self.actions_tx.clone(),
        );
        tokio::spawn(async move {
            let result = client
                .set_session_title_when_idle(session_id, &title, move || {
                    let _ = wait_tx.send(Action::SessionTitleWaiting {
                        session_id,
                        generation,
                    });
                })
                .await;
            let _ = tx.send(Action::SessionTitleResolved {
                session_id,
                generation,
                result,
            });
        });
    }

    fn start_session_model_save(
        &mut self,
        session_id: AgentSessionId,
        requested: String,
        generation: u64,
        queue_pause_generation: u64,
    ) {
        debug_assert!(self.model_config_task.is_none());
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        let task_requested = requested.clone();
        let handle = tokio::spawn(async move {
            let result = client
                .set_session_model_when_idle(session_id, &task_requested, || {})
                .await;
            let _ = tx.send(Action::SessionModelResolved {
                session_id,
                generation,
                requested: Some(task_requested),
                result,
            });
        });
        self.model_config_task = Some(ModelConfigTask {
            session_id,
            generation,
            kind: ModelConfigTaskKind::Save,
            queue_pause_generation: Some(queue_pause_generation),
            handle,
        });
    }

    /// Apply revisioned model authority from a scoped event, HTTP response, or
    /// fenced snapshot. Older authorities can never overwrite newer ones. A
    /// differing local pin remains optimistic in the footer while pending, but
    /// the daemon-owned value is still recorded so its PATCH response can detect
    /// that another surface superseded it.
    fn apply_authoritative_session_model(
        &mut self,
        session_id: AgentSessionId,
        model: &str,
        config_revision: u64,
    ) -> bool {
        if self
            .model_config_revision
            .is_some_and(|current| current > config_revision)
        {
            return false;
        }
        if config_revision != 0
            && self.model_config_revision == Some(config_revision)
            && self
                .authoritative_model
                .as_deref()
                .is_some_and(|current| !crate::shell::client::model_routes_match(current, model))
        {
            // Equal nonzero revisions with different payloads violate daemon
            // authority; retain the first observed value rather than making
            // arrival order authoritative. Revision zero is the additive-wire
            // fallback for a legacy daemon and therefore cannot provide a fence.
            return false;
        }

        self.model_config_revision = Some(config_revision);
        self.authoritative_model = Some(model.to_string());
        let preserve_pending_intent =
            self.pending_model_pin_for_session(session_id)
                .is_some_and(|pending| {
                    !crate::shell::client::model_routes_match(&pending.model, model)
                });
        if !preserve_pending_intent {
            self.model_override = Some(model.to_string());
        }

        let stale_load = self.model_config_task.as_ref().is_some_and(|task| {
            task.session_id == session_id && task.kind == ModelConfigTaskKind::Load
        });
        let has_pending_pin = self.pending_model_pin_for_session(session_id).is_some();
        if stale_load && !has_pending_pin {
            // An ordinary event supersedes a plain binding GET. Reconciliation
            // loads stay owned while any pending pin exists: a matching event's
            // correlated retirement aborts it, while a differing event lets its
            // bounded GET loop terminalize the final mismatch.
            self.abort_model_config_task();
            self.model_config_generation = self.model_config_generation.wrapping_add(1);
        }
        true
    }

    fn model_authority_matches(&self, model: &str, config_revision: u64) -> bool {
        self.model_config_revision == Some(config_revision)
            && self
                .authoritative_model
                .as_deref()
                .is_some_and(|current| crate::shell::client::model_routes_match(current, model))
    }

    fn observe_session_model_authority(
        &mut self,
        session_id: AgentSessionId,
        model: &str,
        config_revision: u64,
    ) {
        if !self.apply_authoritative_session_model(session_id, model, config_revision) {
            return;
        }
        let Some(queue_pause_generation) =
            self.retire_matching_model_pin(session_id, model, config_revision, false)
        else {
            return;
        };
        // Do not recurse ahead of already-buffered B events. Queue the release
        // behind the stream task's current FIFO so newer authority can win.
        let _ = self.actions_tx.send(Action::FinalizeObservedModelPin {
            session_id,
            model: model.to_string(),
            config_revision,
            queue_pause_generation,
        });
    }

    /// A matching revisioned event or fenced snapshot independently proves the
    /// local pin durable. Retire its HTTP task and return the exact model-owned
    /// queue token; the caller releases only after its own state installation is
    /// safe (immediately for an event, after history replacement for a snapshot).
    fn retire_matching_model_pin(
        &mut self,
        session_id: AgentSessionId,
        model: &str,
        config_revision: u64,
        allow_completed_task: bool,
    ) -> Option<u64> {
        if !self.model_authority_matches(model, config_revision) {
            return None;
        }
        let pending = self.pending_model_pin_for_session(session_id)?;
        if !crate::shell::client::model_routes_match(&pending.model, model) {
            return None;
        }
        let task_correlated = self.model_config_task.as_ref().is_some_and(|task| {
            task.session_id == session_id
                && task.generation == pending.generation
                && task.generation == self.model_config_generation
        });
        if !allow_completed_task && !task_correlated {
            return None;
        }
        let queue_pause_generation = pending.queue_pause_generation;
        self.pending_model_pin = None;
        if task_correlated {
            self.abort_model_config_task();
        }
        self.model_override = Some(model.to_string());
        Some(queue_pause_generation)
    }

    fn fail_pending_model_pin(&mut self, session_id: AgentSessionId) -> bool {
        let Some(pending) = self.pending_model_pin_for_session(session_id).cloned() else {
            return false;
        };
        self.pending_model_pin = None;
        self.chat
            .fail_model_queued_prompt(pending.queue_pause_generation);
        if let Some(authoritative) = self.authoritative_model.clone() {
            self.model_override = Some(authoritative);
        }
        true
    }

    /// Refresh the model from the daemon-owned session record. The generation
    /// makes this safe across rapid session switches and model selections.
    fn load_session_model(&mut self, session_id: AgentSessionId) {
        self.model_config_generation = self.model_config_generation.wrapping_add(1);
        self.abort_model_config_task();
        let generation = self.model_config_generation;
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        let handle = tokio::spawn(async move {
            let result = client.session_config(session_id).await;
            let _ = tx.send(Action::SessionModelResolved {
                session_id,
                generation,
                requested: None,
                result,
            });
        });
        self.model_config_task = Some(ModelConfigTask {
            session_id,
            generation,
            kind: ModelConfigTaskKind::Load,
            queue_pause_generation: None,
            handle,
        });
    }

    /// Reconcile a save whose HTTP acknowledgement failed. The server may still
    /// commit and publish after the transport error, so retain the pending pin
    /// while bounded GET retries give either persisted state or its scoped event
    /// time to prove authority.
    fn reconcile_session_model_after_save_error(
        &mut self,
        session_id: AgentSessionId,
        requested: String,
    ) {
        debug_assert!(self.model_config_task.is_none());
        let generation = self.model_config_generation;
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        let handle = tokio::spawn(async move {
            let mut last_result = Err("model reconciliation did not run".to_string());
            for delay_ms in [100_u64, 250, 500, 1_000, 2_000] {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                let attempt = match tokio::time::timeout(
                    Duration::from_secs(5),
                    client.session_config(session_id),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err("model reconciliation timed out".into()),
                };
                let matched = matches!(
                    &attempt,
                    Ok(config)
                        if config.session_id == session_id && crate::shell::client::model_routes_match(&config.model, &requested)
                );
                last_result = attempt;
                if matched {
                    break;
                }
            }
            let _ = tx.send(Action::SessionModelResolved {
                session_id,
                generation,
                requested: None,
                result: last_result,
            });
        });
        self.model_config_task = Some(ModelConfigTask {
            session_id,
            generation,
            kind: ModelConfigTaskKind::Load,
            queue_pause_generation: None,
            handle,
        });
    }

    /// Request cancellation without changing any armed replacement prompt.
    fn request_turn_interrupt(&mut self) {
        if let Some(request_id) = self.active_request_id {
            self.interrupt_pending = false;
            self.set_notice("interrupt requested…".into());
            if tokio::runtime::Handle::try_current().is_ok() {
                let client = self.client.clone();
                let tx = self.actions_tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(Action::InterruptFinished(
                        client.cancel_request(request_id).await,
                    ));
                });
            }
        } else if self.chat.is_busy()
            && !self.chat.has_pending_turn_submission()
            && self.session_id.is_some()
        {
            let session_id = self.session_id.unwrap();
            self.interrupt_pending = false;
            self.set_notice("interrupt requested…".into());
            if tokio::runtime::Handle::try_current().is_ok() {
                let client = self.client.clone();
                let tx = self.actions_tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(Action::InterruptFinished(
                        client.cancel_session_active_request(session_id).await,
                    ));
                });
            }
        } else if self.chat.is_busy() {
            self.interrupt_pending = true;
            self.set_notice("stop armed · cancelling as soon as the turn is accepted".into());
        } else {
            self.interrupt_pending = false;
            self.set_notice("nothing is running".into());
        }
    }

    /// Bind the chat to `id`: abort any superseded stream and subscribe a fresh
    /// self-healing one. Idempotent for the already-bound session.
    fn bind_session_with(&mut self, id: AgentSessionId, replay_first: bool) {
        let replaces_loaded_history = !replay_first;
        if self.session_id != Some(id) || replaces_loaded_history {
            self.chat.reset_session_usage();
            self.flow_poll.ask_now();
            self.chat.reset_session_steer_state();
            // Switching/resuming replaces visible history. Increment even for
            // A→B→A or an explicit A→A resume so queued old envelopes cannot
            // become current merely because the UUID matches.
            let preserve_pre_ack_interrupt = self.session_id.is_none()
                && self.chat.has_pending_turn_submission()
                && self.interrupt_pending;
            if self.session_id.is_some() || replaces_loaded_history {
                self.pending_permission_submit = None;
            }
            self.session_binding_generation = self.session_binding_generation.wrapping_add(1);
            self.active_request_id = None;
            if preserve_pre_ack_interrupt {
                if let Some(pending) = self.pending_interrupt_send.as_mut() {
                    pending.binding_generation = self.session_binding_generation;
                }
            } else {
                self.interrupt_pending = false;
                self.pending_interrupt_send = None;
            }
            self.model_config_revision = None;
            self.authoritative_model = None;
            if self.session_id != Some(id)
                && self
                    .pending_model_pin
                    .as_ref()
                    .is_some_and(|pending| pending.session_id.is_some())
            {
                self.pending_model_pin = None;
            }
            self.clear_compact_hold();
        }
        if self.session_id == Some(id)
            && !replaces_loaded_history
            && self.stream_task.as_ref().is_some_and(|t| !t.is_finished())
        {
            return;
        }
        if let Some(task) = self.stream_task.take() {
            task.abort();
        }
        // The superseded stream's degraded state doesn't describe the fresh
        // subscription below — start it from a neutral SSE source.
        self.health.recover(HealthSource::Sse);
        self.session_id = Some(id);
        if let Some(pending) = self.pending_model_pin.as_mut() {
            if pending.session_id.is_none() {
                pending.session_id = Some(id);
            }
        }
        if let Some(pending) = self.pending_model_pin_for_session(id).cloned() {
            let save_running = self.model_config_task.as_ref().is_some_and(|task| {
                task.session_id == id && task.kind == ModelConfigTaskKind::Save
            });
            if !save_running {
                self.abort_model_config_task();
                self.start_session_model_save(
                    id,
                    pending.model,
                    self.model_config_generation,
                    pending.queue_pause_generation,
                );
            }
        } else {
            self.load_session_model(id);
        }
        self.stream_generation = self.stream_generation.wrapping_add(1);
        self.stream_task = Some(self.client.spawn_event_stream(
            id,
            self.actions_tx.clone(),
            replay_first,
            None,
            self.session_binding_generation,
            self.stream_generation,
        ));
        if self.sessions_requiring_sync.contains(&id) {
            self.begin_compact_reload(
                id,
                self.session_binding_generation,
                "session compact outcome changed while unbound · synchronizing context…",
            );
        } else if self.sessions_with_unknown_turn_outcome.contains(&id) {
            self.chat.adopt_active_turn();
            self.set_notice("checking an interrupted turn acknowledgement…".into());
            self.spawn_session_activity_probe(id, self.session_binding_generation, 0, false, true);
        }
    }

    /// Mint-path bind: fresh chat, replay the session's buffered head.
    fn bind_session(&mut self, id: AgentSessionId) {
        self.bind_session_with(id, true);
    }

    fn attach_pending_new_session_binding(&mut self, id: AgentSessionId) {
        let attached = if let Some(pending) = self.pending_new_session.as_mut() {
            if pending.session_id.is_none() {
                pending.session_id = Some(id);
                pending.binding_generation = self.session_binding_generation;
                true
            } else {
                false
            }
        } else {
            false
        };
        if attached {
            if let Some(request_id) = self.active_request_id {
                self.set_pending_new_session_request(request_id);
                self.start_pending_new_session_cancel(request_id);
            }
        }
    }

    fn set_pending_new_session_request(&mut self, request_id: RequestId) {
        if let Some(pending) = self.pending_new_session.as_mut() {
            if pending.session_id == self.session_id
                && pending.binding_generation == self.session_binding_generation
                && pending.request_id.is_none()
            {
                pending.request_id = Some(request_id);
                pending.cancel_attempts = 0;
            }
        }
    }

    fn start_pending_new_session_cancel(&mut self, request_id: RequestId) {
        let Some((generation, session_id, binding_generation)) =
            self.pending_new_session.as_mut().and_then(|pending| {
                let session_id = pending.session_id?;
                if pending.binding_generation != self.session_binding_generation
                    || self.session_id != Some(session_id)
                    || pending.request_id != Some(request_id)
                    || pending.cancel_attempts >= MAX_NEW_SESSION_CANCEL_ATTEMPTS
                    || pending.settled
                {
                    return None;
                }
                pending.cancel_attempts += 1;
                pending.cancel_in_flight = true;
                Some((pending.generation, session_id, pending.binding_generation))
            })
        else {
            return;
        };
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        tokio::spawn(async move {
            let result = client.cancel_request(request_id).await;
            let _ = tx.send(Action::NewSessionCancelFinished {
                generation,
                session_id,
                binding_generation,
                request_id,
                result,
            });
        });
    }

    /// Reconcile through the daemon's fenced session sync. A cancel response
    /// only confirms that the request was received; only a matching
    /// `TurnFinished` or an idle snapshot with a replay fence may release the
    /// old binding.
    fn kick_pending_new_session_reconciliation(&mut self) {
        let Some(pending) = self.pending_new_session.as_ref() else {
            return;
        };
        if pending.settled
            || pending.reconciliation_paused
            || pending.cancel_in_flight
            || pending.sync_in_flight
            || pending.session_id != self.session_id
            || pending.binding_generation != self.session_binding_generation
        {
            return;
        }
        // Before either TurnStarted or TurnAccepted exposes the daemon request
        // id, the submit POST may still be creating the operation; wait for its
        // acknowledgement/event before probing or trying to cancel it.
        if self.chat.has_pending_turn_submission() && pending.request_id.is_none() {
            return;
        }
        if let Some(request_id) = pending
            .request_id
            .filter(|_| pending.cancel_attempts < MAX_NEW_SESSION_CANCEL_ATTEMPTS)
        {
            self.start_pending_new_session_cancel(request_id);
            return;
        }
        self.start_pending_new_session_sync();
    }

    fn start_pending_new_session_sync(&mut self) {
        self.spawn_pending_new_session_sync(Duration::ZERO);
    }

    fn retry_pending_new_session_sync(&mut self) {
        const MAX_RETRIES: u8 = 5;
        let Some(pending) = self.pending_new_session.as_mut() else {
            return;
        };
        if pending.sync_retry_count >= MAX_RETRIES {
            let can_retry_cancel = pending.request_id.is_some()
                && pending.cancel_attempts < MAX_NEW_SESSION_CANCEL_ATTEMPTS;
            pending.reconciliation_paused = !can_retry_cancel;
            self.set_notice(if can_retry_cancel {
                "new session is still waiting for the active turn to settle".into()
            } else {
                "new session is waiting for authoritative idle state · press /new to retry".into()
            });
            return;
        }
        pending.sync_retry_count += 1;
        let delay_ms = 200_u64.saturating_mul(1_u64 << (pending.sync_retry_count - 1));
        self.spawn_pending_new_session_sync(Duration::from_millis(delay_ms.min(2_000)));
    }

    fn spawn_pending_new_session_sync(&mut self, delay: Duration) {
        if self.chat.has_pending_turn_submission()
            && self
                .pending_new_session
                .as_ref()
                .is_some_and(|pending| pending.request_id.is_none())
        {
            return;
        }
        let Some((generation, session_id, binding_generation)) =
            self.pending_new_session.as_mut().and_then(|pending| {
                let session_id = pending.session_id?;
                if pending.settled
                    || pending.reconciliation_paused
                    || pending.cancel_in_flight
                    || pending.sync_in_flight
                    || pending.binding_generation != self.session_binding_generation
                    || self.session_id != Some(session_id)
                {
                    return None;
                }
                pending.sync_in_flight = true;
                Some((pending.generation, session_id, pending.binding_generation))
            })
        else {
            return;
        };
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        tokio::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let result = client.refresh_compacted_session(session_id).await;
            let _ = tx.send(Action::NewSessionSyncFinished {
                generation,
                session_id,
                binding_generation,
                result,
            });
        });
    }

    /// Resolve a `/cd` argument to a real directory, or say why it isn't one.
    ///
    /// `~`/`~/…` expands against `HOME`, an absolute path is taken as written,
    /// and anything else resolves against the CURRENT workspace root rather
    /// than the process cwd — after a `/cd` those differ, and "relative to
    /// where I am now" is what an operator means. Canonicalizing last both
    /// normalizes `..` and proves the directory exists, so a typo can never
    /// re-root the workbench at a path the file tree would then fail to scan.
    fn resolve_project_path(raw: &str, current_root: &Path) -> Result<PathBuf, String> {
        let candidate = if raw == "~" {
            Self::home_dir()
        } else if let Some(rest) = raw.strip_prefix("~/") {
            Self::home_dir().join(rest)
        } else {
            let p = PathBuf::from(raw);
            if p.is_absolute() {
                p
            } else {
                current_root.join(p)
            }
        };
        let resolved = candidate
            .canonicalize()
            .map_err(|_| format!("no such directory: {}", candidate.display()))?;
        if !resolved.is_dir() {
            return Err(format!("not a directory: {}", resolved.display()));
        }
        Ok(resolved)
    }

    /// Home directory, falling back to `/tmp` when `HOME` is unset.
    fn home_dir() -> PathBuf {
        std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/tmp"))
    }

    fn request_project_commands(&mut self) {
        self.project_commands_generation = self.project_commands_generation.wrapping_add(1);
        let generation = self.project_commands_generation;
        let workspace = self.workspace_root.clone();
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            if let Ok(catalog) = client.project_commands(&workspace).await {
                let _ = tx.send(Action::ProjectCommandsLoaded {
                    workspace,
                    generation,
                    catalog,
                });
            }
        });
    }

    /// Re-root the active project: the cwd new turns mint against AND the roots
    /// of the file tree and graph, so the whole workbench follows when you pick
    /// or `+`-create a session in another worktree. The session rail stays (it
    /// lists the launch project's worktrees); the PTY is left alone (it may have
    /// a live shell). No-ops if already there.
    fn set_active_project(&mut self, cwd: PathBuf) -> bool {
        let s = cwd.to_string_lossy().into_owned();
        if s == self.workspace_root {
            return true;
        }
        if !self.editor.set_root(cwd.clone()) {
            self.set_notice("save or close modified editor tabs before switching projects".into());
            return false;
        }
        self.workspace_root = s;
        self.chat.set_project_commands(Default::default());
        self.request_project_commands();
        self.git_status = git::Status::default();
        self.git_status_generation += 1;
        self.tree.set_root(cwd.clone());
        self.graph.set_root(cwd.clone());
        self.chat.set_mention_root(cwd); // `@` picker follows the project
                                         // Schedule the tree rescan and Git poll on the next tick.
        self.last_tree_scan = Instant::now() - Duration::from_secs(2);
        true
    }

    /// Startup chooser rows: new session, saved-session picker, blank editor,
    /// and graph. Esc dismisses it to the clean chat surface.
    const LAUNCH_ROWS: usize = 4;

    fn launch_key(&mut self, k: crossterm::event::KeyEvent) {
        match k.code {
            KeyCode::Esc => self.launch_open = false,
            KeyCode::Up => self.launch_sel = self.launch_sel.saturating_sub(1),
            KeyCode::Down => self.launch_sel = (self.launch_sel + 1).min(Self::LAUNCH_ROWS - 1),
            KeyCode::Enter | KeyCode::Char(' ') => self.launch_apply(),
            _ => {}
        }
    }

    fn launch_mouse(&mut self, m: crossterm::event::MouseEvent) {
        match m.kind {
            MouseEventKind::ScrollUp => self.launch_sel = self.launch_sel.saturating_sub(1),
            MouseEventKind::ScrollDown => {
                self.launch_sel = (self.launch_sel + 1).min(Self::LAUNCH_ROWS - 1)
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let pos = (m.column, m.row);
                if let Some(index) = self
                    .launch_hit
                    .iter()
                    .find(|(rect, _)| rect_has(*rect, pos))
                    .map(|(_, index)| *index)
                {
                    self.launch_sel = index;
                    self.launch_apply();
                }
            }
            _ => {}
        }
    }

    fn launch_apply(&mut self) {
        match self.launch_sel {
            0 => {
                self.launch_open = false;
                self.dispatch(Action::NewSession);
            }
            1 => self.open_resume_picker(),
            2 => {
                self.launch_open = false;
                self.set_tree_visible_by_operator(true);
                self.show_tree = true;
                self.center = Center::Editor;
                self.focus_to(Focus::Center);
            }
            3 => {
                self.launch_open = false;
                self.center = Center::Graph;
                self.focus_to(Focus::Center);
            }
            _ => {}
        }
    }

    fn open_resume_picker(&mut self) {
        self.resume_sel = 0;
        self.resume_query.clear();
        self.resume_show_all = false;
        self.resume_fallback_global = false;
        self.resume_hidden = Default::default();
        self.resume_sessions.clear();
        self.resume_open = true;
        self.request_resume_sessions();
    }

    fn request_resume_sessions(&mut self) {
        let show_all = self.resume_show_all;
        // A same-mode refresh waits. A show-all toggle must start a new load
        // even while the previous mode's discovery is still in flight; the
        // completion fence drops the stale `include_all`.
        if self.resume_loading && show_all == self.resume_inflight_include_all {
            return;
        }
        self.resume_loading = true;
        self.resume_inflight_include_all = show_all;
        let workspace_root = self.workspace_root.clone();
        let title_epoch = self.session_title_epoch;
        let tx = self.actions_tx.clone();
        let client = self.client.clone();
        tokio::spawn(async move {
            let root = Path::new(&workspace_root);
            let found = crate::shell::sessions::discover_for_resume(&client, root, show_all).await;
            let _ = tx.send(Action::ResumeSessionsLoaded {
                workspace_root,
                include_all: show_all,
                title_epoch,
                fell_back_global: found.fell_back_global,
                hidden: found.hidden,
                sessions: found.sessions,
            });
        });
    }

    /// Sessions matching `resume_query` (title, cwd, or id prefix), in load order.
    fn resume_filtered(&self) -> Vec<&crate::shell::sessions::Session> {
        self.resume_sessions
            .iter()
            .filter(|session| {
                crate::shell::sessions::matches_resume_query(session, &self.resume_query)
            })
            .collect()
    }

    fn resume_key(&mut self, k: crossterm::event::KeyEvent) {
        let n = self.resume_filtered().len();
        match k.code {
            KeyCode::Esc => {
                if self.resume_query.is_empty() {
                    self.resume_open = false;
                } else {
                    self.resume_query.clear();
                    self.resume_sel = 0;
                }
            }
            KeyCode::Up => self.resume_sel = self.resume_sel.saturating_sub(1),
            KeyCode::Down => {
                if n > 0 {
                    self.resume_sel = (self.resume_sel + 1).min(n - 1);
                }
            }
            KeyCode::Enter => self.resume_apply(),
            KeyCode::Char('a') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                self.resume_show_all = !self.resume_show_all;
                self.resume_sel = 0;
                self.request_resume_sessions();
            }
            KeyCode::Char('r') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                self.request_resume_sessions();
            }
            KeyCode::Backspace => {
                self.resume_query.pop();
                self.resume_sel = 0;
            }
            KeyCode::Char(c)
                if !k.modifiers.contains(KeyModifiers::CONTROL)
                    && !k.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.resume_query.push(c);
                self.resume_sel = 0;
            }
            _ => {}
        }
    }

    fn resume_mouse(&mut self, m: crossterm::event::MouseEvent) {
        let n = self.resume_filtered().len();
        match m.kind {
            MouseEventKind::ScrollUp => self.resume_sel = self.resume_sel.saturating_sub(1),
            MouseEventKind::ScrollDown => {
                if n > 0 {
                    self.resume_sel = (self.resume_sel + 1).min(n - 1);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let pos = (m.column, m.row);
                if let Some(index) = self
                    .resume_hit
                    .iter()
                    .find(|(rect, _)| rect_has(*rect, pos))
                    .map(|(_, index)| *index)
                {
                    self.resume_sel = index;
                    self.resume_apply();
                }
            }
            _ => {}
        }
    }

    fn resume_apply(&mut self) {
        let Some(session) = self
            .resume_filtered()
            .get(self.resume_sel)
            .map(|session| (*session).clone())
        else {
            return;
        };
        let Ok(id) = uuid::Uuid::parse_str(&session.id) else {
            self.set_notice("session cannot be resumed".into());
            return;
        };
        self.resume_open = false;
        self.launch_open = false;
        self.dispatch(Action::ResumeSession {
            id: AgentSessionId(id),
            cwd: session.cwd,
        });
    }

    fn accept_permission_settings(&mut self, settings: &PermissionSettingsResponse) {
        if settings.effective != PermissionMode::SkipAll {
            self.skip_all_requests.clear();
        }
        self.permissions_persisted = settings.persisted;
        self.permissions_effective = Some(settings.effective);
        self.permissions_env_override = settings.env_override;
        self.permissions_sel =
            permission_mode_index(settings.persisted.unwrap_or(settings.effective));
    }

    fn permissions_key(&mut self, k: crossterm::event::KeyEvent) {
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => self.permissions_open = false,
            KeyCode::Up | KeyCode::Char('k') => {
                self.permissions_sel = self.permissions_sel.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.permissions_sel = (self.permissions_sel + 1).min(PERMISSION_OPTIONS.len() - 1);
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.permissions_apply(),
            _ => {}
        }
    }

    fn permissions_mouse(&mut self, m: crossterm::event::MouseEvent) {
        match m.kind {
            MouseEventKind::ScrollUp => {
                self.permissions_sel = self.permissions_sel.saturating_sub(1);
            }
            MouseEventKind::ScrollDown => {
                self.permissions_sel = (self.permissions_sel + 1).min(PERMISSION_OPTIONS.len() - 1);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let pos = (m.column, m.row);
                if let Some(index) = self
                    .permissions_hit
                    .iter()
                    .find(|(rect, _)| rect_has(*rect, pos))
                    .map(|(_, index)| *index)
                {
                    self.permissions_sel = index;
                    self.permissions_apply();
                }
            }
            _ => {}
        }
    }

    fn permissions_apply(&mut self) {
        if self.permissions_loading || self.permissions_saving {
            return;
        }
        let mode = PERMISSION_OPTIONS[self.permissions_sel].0;
        self.permissions_saving = true;
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(Action::PermissionModeSaved(
                client.set_permission_mode(mode).await,
            ));
        });
    }

    /// Number of interactive rows in the `/settings` overlay.
    const SETTINGS_ROWS: usize = 5;

    /// Drive the `/settings` overlay: ↑↓/jk move, Enter/Space toggle, ←/→ adjust
    /// the dock height row, Esc/q close.
    fn settings_key(&mut self, k: crossterm::event::KeyEvent) {
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => self.settings_open = false,
            KeyCode::Up | KeyCode::Char('k') => {
                self.settings_sel = self.settings_sel.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.settings_sel = (self.settings_sel + 1).min(Self::SETTINGS_ROWS - 1);
            }
            KeyCode::Left if self.settings_sel == 3 => self.resize_term(-2),
            KeyCode::Right if self.settings_sel == 3 => self.resize_term(2),
            KeyCode::Enter | KeyCode::Char(' ') => match self.settings_sel {
                0 => self.set_sessions_visible(!self.show_sessions),
                1 => self.set_tree_visible_by_operator(!self.show_tree),
                2 => self.show_term = !self.show_term,
                3 => {} // height adjusts with ←/→
                4 => self.chat.toggle_tools_expanded(),
                _ => {}
            },
            _ => {}
        }
    }

    // The add row uses the index just past the catalog. Its visual position
    // is at the end of Local, even when other catalog groups follow.
    fn models_add_position(&self) -> Option<usize> {
        self.models_pull_peers.as_ref()?;
        Some(
            self.models_entries
                .iter()
                .rposition(|entry| entry.group == "Local")
                .map_or(self.models_entries.len(), |idx| idx + 1),
        )
    }

    fn models_move(&mut self, delta: isize) {
        let len = self.models_entries.len();
        if let Some(add) = self.models_add_position() {
            let position = if self.models_sel == len {
                add
            } else {
                self.models_sel + usize::from(self.models_sel >= add)
            };
            let next = position.saturating_add_signed(delta).min(len);
            self.models_sel = if next == add {
                len
            } else {
                next - usize::from(next > add)
            };
        } else {
            self.models_sel = self
                .models_sel
                .saturating_add_signed(delta)
                .min(len.saturating_sub(1));
        }
    }

    fn models_pull_key(&mut self, key: crossterm::event::KeyEvent) {
        if key.code == KeyCode::Esc {
            self.models_pull_form = None;
            return;
        }
        let Some(form) = self.models_pull_form.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Enter => {
                let (name, context) = match form.request() {
                    Ok(request) => request,
                    Err(error) => {
                        form.error = Some(error);
                        return;
                    }
                };
                let endpoint = form.machines[form.machine].clone();
                self.models_pull_form = None;
                self.models_pull_running = true;
                self.models_pull_text = Some(format!("↓ {name}  starting…"));
                let client = self.client.clone();
                let tx = self.actions_tx.clone();
                tokio::spawn(async move {
                    let (notice, catalog) =
                        match client.start_model_pull(&endpoint, &name, context).await {
                            Ok(job) => {
                                let text = format!("↓ {name}  starting…");
                                let _ = tx.send(Action::ModelPullProgress(job, text));
                                poll_model_pull(&client, &tx, job, &name).await
                            }
                            Err(error) => (Some(error), None),
                        };
                    let _ = tx.send(Action::ModelPullFinished { notice, catalog });
                });
            }
            _ => form.edit(key),
        }
    }

    /// Keys for the `/models` picker overlay: ↑/↓ move, ⏎ applies the model
    /// and staged effort, ←/→ stage a level offered for the HIGHLIGHTED model,
    /// Esc/q discard staged effort. Enter on a not-ready model explains why.
    fn models_key(&mut self, k: crossterm::event::KeyEvent) {
        if self.models_pull_form.is_some() {
            self.models_pull_key(k);
            return;
        }
        if self.models_load_confirm.is_some() {
            match k.code {
                KeyCode::Char('y') => self.models_request_load(),
                KeyCode::Char('n') | KeyCode::Esc => self.models_load_confirm = None,
                _ => {}
            }
            return;
        }
        match k.code {
            KeyCode::Char('a') if !self.models_loading => {
                self.models_show_all = !self.models_show_all;
                self.models_rebuild();
            }
            KeyCode::Char('l') => self.models_request_load(),
            KeyCode::Esc | KeyCode::Char('q') => self.models_close(),
            KeyCode::Up | KeyCode::Char('k') => self.models_move(-1),
            KeyCode::Down | KeyCode::Char('j') => self.models_move(1),
            KeyCode::Left => {
                let allowed = self.highlighted_effort_levels();
                let current = self
                    .models_thinking_override
                    .unwrap_or(self.thinking_override);
                self.models_thinking_override = Some(cycle_thinking(current, -1, &allowed));
            }
            KeyCode::Right => {
                let allowed = self.highlighted_effort_levels();
                let current = self
                    .models_thinking_override
                    .unwrap_or(self.thinking_override);
                self.models_thinking_override = Some(cycle_thinking(current, 1, &allowed));
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.models_apply(),
            KeyCode::Char('r') => self.dispatch(Action::OpenModels),
            KeyCode::Char('x') if self.models_sel == self.models_entries.len() => {
                if let Some(job) = self.models_pull_job {
                    let client = self.client.clone();
                    tokio::spawn(async move { client.cancel_model_pull(job).await });
                }
            }
            _ => {}
        }
    }

    fn models_request_load(&mut self) {
        let confirmed = self.models_load_confirm.take();
        self.models_load_notice = None;
        match self.models_load_target() {
            Err(reason) => self.models_load_notice = Some(reason.into()),
            Ok((route, warning)) => {
                if confirmed.as_ref().is_some_and(|(id, _)| id != &route) {
                    self.models_load_notice =
                        Some("The highlighted model changed. Press l to review the load.".into());
                    return;
                }
                if let Some(warning) = warning {
                    if confirmed
                        .as_ref()
                        .is_none_or(|(_, prior)| prior != &warning)
                    {
                        self.models_load_confirm = Some((route, warning));
                        return;
                    }
                }
                self.models_preloads.insert(route.clone(), None);
                let client = self.client.clone();
                let tx = self.actions_tx.clone();
                tokio::spawn(async move {
                    let result = client.load_model(&route).await;
                    let _ = tx.send(Action::ModelLoadStarted { route, result });
                });
            }
        }
    }

    fn models_load_target(&self) -> Result<(String, Option<String>), &'static str> {
        if self.models_loading {
            return Err("The model catalog is still loading.");
        }
        let entry = self
            .models_entries
            .get(self.models_sel)
            .ok_or("No model highlighted.")?;
        if !entry.ready {
            return Err("This model is unavailable.");
        }
        if !matches!(entry.provider.as_str(), "ollama" | "mesh") {
            return Err(
                if entry.local.is_some()
                    || matches!(entry.provider.as_str(), "llama-cpp" | "openai-compatible")
                {
                    "Loading is only supported for Ollama models."
                } else {
                    "Hosted models cannot be loaded here."
                },
            );
        }
        match entry.local.as_ref().and_then(|local| local.loaded) {
            Some(true) => return Err("This model is already loaded."),
            Some(false) => {}
            None => return Err("Ollama load state is unavailable for this model."),
        }
        let endpoint = entry
            .local
            .as_ref()
            .and_then(|local| local.endpoint.as_deref())
            .filter(|name| !name.is_empty())
            .ok_or("This model has no known endpoint.")?;
        let route = model_preload_route(entry);
        if self.models_preloads.contains_key(&route) {
            return Err("This model is already loading.");
        }
        let mut loaded: Vec<_> = self
            .models_entries
            .iter()
            .filter(|other| other.id != entry.id)
            .filter(|other| {
                other.local.as_ref().is_some_and(|local| {
                    local.loaded == Some(true) && local.endpoint.as_deref() == Some(endpoint)
                })
            })
            .map(model_preload_name)
            .collect();
        loaded.sort_unstable();
        loaded.dedup();
        let warning = (!loaded.is_empty()).then(|| {
            let pronoun = if loaded.len() == 1 { "it" } else { "them" };
            format!(
                "Load {} on {endpoint}? {endpoint} has {} loaded; Ollama may unload {pronoun}. y/n",
                model_preload_name(entry),
                loaded.join(", ")
            )
        });
        Ok((route, warning))
    }

    fn models_poll_loads(&mut self, now: Instant) -> bool {
        let before = self.models_preloads.len();
        self.models_preloads
            .retain(|_, deadline| deadline.is_none_or(|end| now < end));
        let expired = self.models_preloads.len() < before;
        if expired {
            self.models_load_notice =
                Some("The model did not report loaded within 3 minutes.".into());
        }
        if !self.models_polling
            && now >= self.models_next_poll
            && self.models_preloads.values().any(Option::is_some)
        {
            self.models_polling = true;
            self.models_next_poll = now + Duration::from_secs(3);
            let client = self.client.clone();
            let tx = self.actions_tx.clone();
            tokio::spawn(async move {
                let _ = tx.send(Action::ModelLoadPolled(client.models().await));
            });
        }
        expired && self.models_open
    }

    fn models_update_loads(&mut self, mut response: crate::shell::client::ModelsResponse) {
        // Without a picker, into_choices uses routes (or legacy models) itself.
        let routes = if response.picker.is_some() {
            response.routes.take().unwrap_or_default()
        } else {
            Vec::new()
        };
        let peers = response.pull_peers.take();
        let (current, entries) = response.into_choices();
        for entry in entries.iter().chain(&routes) {
            if entry
                .local
                .as_ref()
                .is_some_and(|local| local.loaded == Some(true))
            {
                let route = model_preload_route(entry);
                if self
                    .models_preloads
                    .get(&route)
                    .is_some_and(Option::is_some)
                {
                    self.models_preloads.remove(&route);
                }
            }
        }
        let advisor = self
            .advisor_models()
            .get(self.advisor_sel.saturating_sub(1))
            .filter(|_| self.advisor_sel > 0)
            .map(|entry| entry.id.clone());
        self.models_picker = order_models(entries);
        self.models_routes = routes;
        self.models_current = current;
        self.models_rebuild();
        if peers.is_some() {
            self.models_pull_peers = peers;
        }
        if self.advisor_open {
            self.advisor_sel = advisor
                .and_then(|id| {
                    self.advisor_models()
                        .iter()
                        .position(|entry| entry.id == id)
                })
                .map_or(0, |idx| idx + 1);
        }
    }

    fn models_rebuild(&mut self) {
        let add_selected =
            self.models_add_position().is_some() && self.models_sel == self.models_entries.len();
        let highlighted = self
            .models_entries
            .get(self.models_sel)
            .map(|entry| entry.id.clone());
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        let extra = self.models_routes.iter().filter(|_| self.models_show_all);
        for entry in self.models_picker.iter().chain(extra) {
            if !seen.insert(&entry.id) {
                continue;
            }
            if self.models_show_all || entry.visible_by_default() {
                entries.push(entry.clone());
            }
        }
        self.models_entries = order_models(entries);
        self.models_hit.clear();
        let active = self.model_override.as_ref().unwrap_or(&self.models_current);
        self.models_sel = if add_selected {
            self.models_entries.len()
        } else {
            highlighted
                .and_then(|id| self.models_entries.iter().position(|entry| entry.id == id))
                .or_else(|| {
                    self.models_entries.iter().position(|entry| {
                        crate::shell::client::model_routes_match(&entry.id, active)
                    })
                })
                .unwrap_or(0)
        };
    }

    /// The highlighted `/models` entry's catalog effort levels. Empty when
    /// nothing is highlighted (still loading) or the route's encoder sends no
    /// effort parameter — either way the cycler offers only `default`.
    fn highlighted_effort_levels(&self) -> Vec<String> {
        self.models_entries
            .get(self.models_sel)
            .map(|e| e.effort_levels.clone())
            .unwrap_or_default()
    }

    /// Mouse for the `/models` picker: click a row to select it, click the
    /// selected row (or double-click) to apply, wheel scrolls the cursor,
    /// click outside the modal closes it.
    fn models_mouse(&mut self, m: crossterm::event::MouseEvent) {
        if self.models_load_confirm.is_some() || self.models_pull_form.is_some() {
            return;
        }
        let pos = (m.column, m.row);
        match m.kind {
            MouseEventKind::ScrollUp => self.models_move(-1),
            MouseEventKind::ScrollDown => self.models_move(1),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((_, idx)) = self
                    .models_hit
                    .iter()
                    .find(|(r, _)| rect_has(*r, pos))
                    .copied()
                {
                    if idx == self.models_sel {
                        self.models_apply();
                    } else {
                        self.models_sel = idx;
                    }
                } else if !self.models_hit.iter().any(|(r, _)| rect_has(*r, pos)) {
                    // Outside every row: close only when outside the modal
                    // frame entirely (the hit list spans the modal body, so a
                    // click on padding keeps it open harmlessly).
                    self.models_close();
                }
            }
            _ => {}
        }
    }

    /// Apply the picker selection through the same authoritative action as
    /// `/model`: update immediately and persist a bound session through the
    /// daemon config PATCH. Not-ready models don't apply — the status line says
    /// what's missing instead.
    fn models_apply(&mut self) {
        if self.models_loading {
            return;
        }
        if self.models_sel == self.models_entries.len() {
            if let Some(peers) = self
                .models_pull_peers
                .as_ref()
                .filter(|_| !self.models_pull_running)
            {
                self.models_pull_form = Some(ModelPullForm::new(peers.clone()));
            }
            return;
        }
        let Some(entry) = self.models_entries.get(self.models_sel) else {
            return;
        };
        if !entry.ready {
            self.set_notice(format!(
                "{} has no credential ({})",
                entry.id, entry.provider
            ));
            return;
        }
        // A level the applied model's encoder doesn't distinguish would be
        // silently folded or ignored — snap to `default` so the daemon's
        // global setting stays in force instead of a no-op pin.
        self.thinking_override = self.staged_model_thinking();
        let id = entry.id.clone();
        self.models_open = false;
        self.models_thinking_override = None;
        self.dispatch(Action::SetModel(id));
    }

    fn models_close(&mut self) {
        self.models_pull_form = None;
        self.models_load_confirm = None;
        self.models_open = false;
        self.models_thinking_override = None;
    }

    fn staged_model_thinking(&self) -> Option<ThinkingLevel> {
        let staged = self
            .models_thinking_override
            .unwrap_or(self.thinking_override);
        match (staged, self.models_entries.get(self.models_sel)) {
            (Some(level), Some(entry)) if entry.ready && !entry.offers_thinking_level(level) => {
                None
            }
            _ => staged,
        }
    }

    // ── /advisor picker ──────────────────────────────────────────────────────

    /// The ready models eligible to be an advisor (only credentialed ones can
    /// actually run the review). Row 0 of the overlay is always the "off" pick,
    /// so a click/selection at index `i` means: 0 → off, i≥1 → this[i-1].
    fn advisor_models(&self) -> Vec<&ModelEntry> {
        self.models_picker.iter().filter(|m| m.ready).collect()
    }

    /// Seat the advisor cursor on the current selection: the enabled model, or
    /// row 0 (off) when disabled/unset.
    fn seat_advisor_cursor(&mut self) {
        self.advisor_sel = match &self.advisor_ctl {
            Some(c) if c.enabled => c
                .model
                .as_deref()
                .and_then(|m| self.advisor_models().iter().position(|e| e.id == m))
                .map(|i| i + 1)
                .unwrap_or(0),
            _ => 0,
        };
    }

    fn advisor_key(&mut self, k: crossterm::event::KeyEvent) {
        let rows = self.advisor_models().len() + 1; // +1 for the "off" row
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => self.advisor_open = false,
            KeyCode::Up | KeyCode::Char('k') => {
                self.advisor_sel = self.advisor_sel.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.advisor_sel = (self.advisor_sel + 1).min(rows - 1);
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.advisor_apply(),
            _ => {}
        }
    }

    fn advisor_mouse(&mut self, m: crossterm::event::MouseEvent) {
        let pos = (m.column, m.row);
        let rows = self.advisor_models().len() + 1;
        match m.kind {
            MouseEventKind::ScrollUp => self.advisor_sel = self.advisor_sel.saturating_sub(1),
            MouseEventKind::ScrollDown => {
                self.advisor_sel = (self.advisor_sel + 1).min(rows - 1);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((_, idx)) = self
                    .advisor_hit
                    .iter()
                    .find(|(r, _)| rect_has(*r, pos))
                    .copied()
                {
                    if idx == self.advisor_sel {
                        self.advisor_apply();
                    } else {
                        self.advisor_sel = idx;
                    }
                } else {
                    self.advisor_open = false;
                }
            }
            _ => {}
        }
    }

    /// Apply the advisor selection: row 0 turns the advisor OFF for this
    /// session; any model row turns it ON reviewing on that model. Both send an
    /// explicit per-turn override (`advisor_ctl`) so the choice wins over the
    /// daemon's global config until changed.
    fn advisor_apply(&mut self) {
        use ocean_agent_sdk::AdvisorControl;
        if self.advisor_sel == 0 {
            self.advisor_ctl = Some(AdvisorControl {
                enabled: false,
                model: None,
            });
        } else {
            let models = self.advisor_models();
            let Some(entry) = models.get(self.advisor_sel - 1) else {
                return;
            };
            let id = entry.id.clone();
            self.advisor_ctl = Some(AdvisorControl {
                enabled: true,
                model: Some(id.clone()),
            });
        }
        self.advisor_open = false;
    }

    /// Render the `/advisor` picker: an "off" row over the ready models, with
    /// the current pick dotted. Mirrors the `/models` modal skin.
    fn draw_advisor(&mut self, frame: &mut ratatui::Frame) {
        use ratatui::widgets::{Block, Borders, Clear};
        let full = frame.area();
        let width = 60u16.min(full.width.saturating_sub(4));
        // Snapshot (label, id) so the render loop can mutate `advisor_hit`
        // without holding an immutable borrow of `self` through the models.
        let models: Vec<(String, String)> = self
            .advisor_models()
            .iter()
            .map(|e| (e.label.clone(), e.id.clone()))
            .collect();
        let row_count = models.len() as u16 + 1; // off + models
        let height = (row_count + 4).min(full.height.saturating_sub(4)).max(6);
        let x = full.x + (full.width.saturating_sub(width)) / 2;
        let y = full.y + (full.height.saturating_sub(height)) / 2;
        let area = Rect::new(x, y, width, height);

        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::EDGE).bg(theme::SLATE))
            .style(Style::default().bg(theme::SLATE))
            .title(Span::styled(
                " ADVISOR ",
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.advisor_hit.clear();
        if inner.width == 0 || inner.height < 2 {
            return;
        }

        if self.models_loading && models.is_empty() {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    "loading registry…",
                    Style::default().fg(theme::COMMENT),
                ))
                .style(Style::default().bg(theme::SLATE)),
                Rect::new(inner.x + 1, inner.y + 1, inner.width.saturating_sub(2), 1),
            );
            return;
        }

        let view_h = inner.height.saturating_sub(1) as usize;
        // Rows: 0 = off, 1..=N = models. Build labels then window to fit.
        let total = models.len() + 1;
        let scroll = self
            .advisor_sel
            .saturating_sub(view_h.saturating_sub(1))
            .min(total.saturating_sub(view_h));
        for ri in scroll..total.min(scroll + view_h) {
            let ry = inner.y + (ri - scroll) as u16;
            let selected = ri == self.advisor_sel;
            let bed = if selected { theme::BG_HL } else { theme::SLATE };
            let marker = if selected { g("▎", "|") } else { " " };
            let (dot, label, id, fg) = if ri == 0 {
                let active = matches!(&self.advisor_ctl, Some(c) if !c.enabled)
                    || self.advisor_ctl.is_none();
                (
                    if matches!(&self.advisor_ctl, Some(c) if !c.enabled) {
                        g("● ", "* ")
                    } else {
                        "  "
                    },
                    "off".to_string(),
                    String::new(),
                    if active { theme::FG } else { theme::COMMENT },
                )
            } else {
                let (label, id) = &models[ri - 1];
                let active = matches!(&self.advisor_ctl, Some(c) if c.enabled && c.model.as_deref() == Some(id.as_str()));
                (
                    if active { g("● ", "* ") } else { "  " },
                    label.clone(),
                    id.clone(),
                    theme::FG,
                )
            };
            let left = format!("{marker} {dot}{label}");
            let pad = (inner.width as usize)
                .saturating_sub(left.chars().count() + id.chars().count() + 1);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        left,
                        Style::default().fg(fg).add_modifier(if selected {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                    ),
                    Span::raw(" ".repeat(pad)),
                    Span::styled(id, Style::default().fg(theme::COMMENT)),
                ]))
                .style(Style::default().bg(bed)),
                Rect::new(inner.x, ry, inner.width, 1),
            );
            self.advisor_hit
                .push((Rect::new(inner.x, ry, inner.width, 1), ri));
        }
    }

    /// `/beam`: hand the bound session to another device. A published web surface
    /// has an address for the session: copy it, and let the chat draw its QR code.
    /// Without one, connecting the device is the way there.
    fn beam(&mut self, surface: Option<String>) -> Option<Action> {
        let Some(surface) = surface else {
            return Some(Action::Connect(connect::ConnectAction::Open));
        };
        let Some(id) = self.session_id else {
            self.set_notice("no session yet — send a message first".into());
            return None;
        };
        let url = format!("{surface}/?session={id}");
        let text = url.clone();
        let tx = self.actions_tx.clone();
        tokio::spawn(async move {
            if let Err(e) = copy_to_clipboard(&text) {
                let _ = tx.send(Action::Status(format!("copy failed: {e}")));
            }
        });
        Some(Action::BeamReady { url })
    }

    /// Open the panel on `topic` and ask the daemon for what it shows.
    fn open_inspect(&mut self, topic: Topic) {
        let session_id = self.session_id;
        if session_id.is_none() && matches!(topic, Topic::Context | Topic::Changes | Topic::Jobs) {
            self.set_notice("no session yet — send a message first".into());
            return;
        }
        let request = self.open_panel(topic);
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        let cwd = self.workspace_root.clone();
        tokio::spawn(async move {
            let show = |answer: Result<Answer, String>| {
                let answer = answer.map(Arc::new);
                let _ = tx.send(Action::InspectLoaded { request, answer });
            };
            let answer = match (topic, session_id) {
                (Topic::Extensions, _) => client.extensions().await.map(Answer::Extensions),
                (Topic::Spend, _) => return spend::ask(&client, session_id, show).await,
                (Topic::Rules, _) => client.rules(&cwd).await.map(Answer::Rules),
                (Topic::LanguageServers, _) => client.lsp(&cwd).await.map(Answer::LanguageServers),
                (Topic::Context, Some(id)) => client.session_context(id).await.map(Answer::Context),
                (Topic::Changes, Some(id)) => client
                    .session_diff(id)
                    .await
                    .map(|diff| Answer::Changes(diff.into())),
                (Topic::Jobs, Some(id)) => client.jobs(id).await.map(Answer::Jobs),
                (Topic::Context | Topic::Changes | Topic::Jobs, None) | (Topic::ToolServers, _) => {
                    return
                }
            };
            show(answer);
        });
    }

    /// Trust the project that the open `/rules` panel shows, then show its rules
    /// again.
    fn trust_project(&mut self, skills: UntrustedSkills) {
        let request = self.inspect_request;
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        let cwd = self.workspace_root.clone();
        tokio::spawn(async move {
            let answer = match client.trust_project(&skills).await {
                Ok(()) => client.rules(&cwd).await,
                Err(error) => Err(error.to_string()),
            };
            let answer = answer.map(|rules| Arc::new(Answer::Rules(rules)));
            let _ = tx.send(Action::InspectLoaded { request, answer });
        });
    }

    /// Open an empty panel. Its answers carry the number that this gives back.
    fn open_panel(&mut self, topic: Topic) -> u64 {
        self.inspect_request += 1;
        self.inspect = Some(inspect::Panel::new(
            topic,
            self.inspect_request,
            Self::home_dir(),
        ));
        self.inspect_request
    }

    /// Run what was typed after `/mcp`. The panel shows all that it said so far. A
    /// sign-in goes on when the panel is closed, so the end is a notice as well.
    fn run_mcp(&mut self, line: String) {
        let request = self.open_panel(Topic::ToolServers);
        let url = self.client.base_url().to_owned();
        let cwd = self.workspace_root.clone();
        let tx = self.actions_tx.clone();
        tokio::spawn(async move {
            let said = std::sync::Mutex::new(String::new());
            let say = |text: String| {
                let mut said = said.lock().unwrap();
                said.push_str(&text);
                said.push('\n');
                let answer = Ok(Arc::new(Answer::ToolServers(said.clone())));
                let _ = tx.send(Action::InspectLoaded { request, answer });
            };
            if let Err(error) = ocean_cli::typed_mcp(&line, &url, &cwd, &say).await {
                say(format!("{error:#}"));
            }
            let said = said.into_inner().unwrap();
            let end = said.trim_end().lines().last().unwrap_or_default();
            if !line.trim().is_empty() {
                let _ = tx.send(Action::Status(end.to_owned()));
            }
        });
    }

    /// Write a handover of the bound session or, without one, look for the
    /// newest in the workspace.
    fn hand_over(&mut self, note: &str) {
        if self.handoff_in_flight {
            self.set_notice("the last /handoff is still in progress".into());
            return;
        }
        self.handoff_in_flight = true;
        let session_id = self.session_id;
        let note = note.to_string();
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        let cwd = self.workspace_root.clone();
        tokio::spawn(async move {
            let result = match session_id {
                Some(id) => {
                    let note = (!note.is_empty()).then(|| note.clone());
                    client.write_handoff(id, note).await.map(Some)
                }
                None => client.latest_handoff(&cwd).await,
            };
            let _ = tx.send(Action::HandoffFinished {
                session_id,
                note,
                result,
            });
        });
    }

    fn handed_over(
        &mut self,
        session_id: Option<AgentSessionId>,
        note: &str,
        result: &Result<Option<HandoffFile>, String>,
    ) -> Option<Action> {
        self.handoff_in_flight = false;
        let still_open = self.session_id == session_id;
        match (result, session_id) {
            (Err(error), _) => self.set_notice(format!("/handoff failed · {error}")),
            (Ok(None), _) => self.set_notice(
                "no handover in this folder yet · run /handoff in the chat to hand over".into(),
            ),
            (Ok(Some(handoff)), Some(_)) if still_open => self.chat.push_handoff(&handoff.path),
            (Ok(Some(_)), Some(_)) => {
                self.set_notice("handover written · /handoff continues from it".into());
            }
            (Ok(Some(handoff)), None) if still_open => {
                let mut about = format!("handover written {}", inspect::since(handoff.written_ms));
                if let Some(branch) = &handoff.git_branch {
                    about += &format!(" on {branch}");
                }
                self.set_notice(about);
                return Some(Action::ComposerInsert(continue_from(handoff, note)));
            }
            // The new chat has begun without it.
            (Ok(Some(_)), None) => {}
        }
        None
    }

    // ── /memory browser ──────────────────────────────────────────────────────

    /// The memories matching the current search filter (case-insensitive
    /// substring over the text), preserving newest-first store order.
    fn memory_filtered(&self) -> Vec<&crate::shell::client::MemoryEntry> {
        let q = self.memory_query.to_lowercase();
        self.memory_entries
            .iter()
            .filter(|m| q.is_empty() || m.text.to_lowercase().contains(&q))
            .collect()
    }

    fn memory_key(&mut self, k: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode;
        let n = self.memory_filtered().len();
        match k.code {
            KeyCode::Esc => self.memory_open = false,
            KeyCode::Up => self.memory_sel = self.memory_sel.saturating_sub(1),
            KeyCode::Down => {
                if n > 0 {
                    self.memory_sel = (self.memory_sel + 1).min(n - 1);
                }
            }
            // Enter copies the selected memory's text to the clipboard.
            KeyCode::Enter => {
                if let Some(m) = self.memory_filtered().get(self.memory_sel) {
                    let text = m.text.clone();
                    if let Err(e) = copy_to_clipboard(&text) {
                        self.set_notice(format!("copy failed: {e}"));
                    }
                }
                self.memory_open = false;
            }
            KeyCode::Backspace => {
                self.memory_query.pop();
                self.memory_sel = 0;
            }
            KeyCode::Char(c) => {
                self.memory_query.push(c);
                self.memory_sel = 0;
            }
            _ => {}
        }
    }

    fn memory_mouse(&mut self, m: crossterm::event::MouseEvent) {
        let n = self.memory_filtered().len();
        match m.kind {
            MouseEventKind::ScrollUp => self.memory_sel = self.memory_sel.saturating_sub(1),
            MouseEventKind::ScrollDown => {
                if n > 0 {
                    self.memory_sel = (self.memory_sel + 1).min(n - 1);
                }
            }
            // A click anywhere outside just closes (rows aren't individually
            // hit-tested — this is a browse/search view, Enter copies).
            MouseEventKind::Down(MouseButton::Left) => self.memory_open = false,
            _ => {}
        }
    }

    /// Render the `/memory` browser: a search box, then the retained memories
    /// (kind badge + text, newest first), filtered by the query. Enter copies
    /// the selected memory's text; Esc closes.
    fn draw_memory(&mut self, frame: &mut ratatui::Frame) {
        use ratatui::widgets::{Block, Borders, Clear};
        let full = frame.area();
        let width = 76u16.min(full.width.saturating_sub(4));
        let height = full.height.saturating_sub(4).clamp(8, 30);
        let x = full.x + (full.width.saturating_sub(width)) / 2;
        let y = full.y + (full.height.saturating_sub(height)) / 2;
        let area = Rect::new(x, y, width, height);

        frame.render_widget(Clear, area);
        let count = self.memory_entries.len();
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::EDGE).bg(theme::SLATE))
            .style(Style::default().bg(theme::SLATE))
            .title(Span::styled(
                format!(" MEMORY {count} "),
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height < 3 {
            return;
        }

        // Search row.
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" search ", Style::default().fg(theme::COMMENT)),
                Span::styled(
                    format!("{}{}", self.memory_query, g("▏", "_")),
                    Style::default().fg(theme::FG),
                ),
            ]))
            .style(Style::default().bg(theme::BG_HL)),
            Rect::new(inner.x, inner.y, inner.width, 1),
        );

        let filtered = self.memory_filtered();
        let list_top = inner.y + 1;
        let view_h = inner.height.saturating_sub(2) as usize; // search row + footer
        if self.memory_loading {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    "loading…",
                    Style::default().fg(theme::COMMENT),
                ))
                .style(Style::default().bg(theme::SLATE)),
                Rect::new(inner.x + 1, list_top, inner.width.saturating_sub(2), 1),
            );
            return;
        }
        if filtered.is_empty() {
            let msg = if count == 0 {
                "no memories retained yet"
            } else {
                "no matches"
            };
            frame.render_widget(
                Paragraph::new(Span::styled(msg, Style::default().fg(theme::COMMENT)))
                    .style(Style::default().bg(theme::SLATE)),
                Rect::new(inner.x + 1, list_top, inner.width.saturating_sub(2), 1),
            );
            return;
        }

        let sel = self.memory_sel.min(filtered.len() - 1);
        let scroll = sel
            .saturating_sub(view_h.saturating_sub(1))
            .min(filtered.len().saturating_sub(view_h));
        for (vi, m) in filtered.iter().enumerate().skip(scroll).take(view_h) {
            let ry = list_top + (vi - scroll) as u16;
            let selected = vi == sel;
            let bed = if selected { theme::BG_HL } else { theme::SLATE };
            let marker = if selected { g("▎", "|") } else { " " };
            let badge = format!("[{}]", short_kind(&m.kind));
            let left = format!("{marker} {badge} ");
            let text_w = (inner.width as usize).saturating_sub(left.chars().count());
            let text = truncate_str(&m.text, text_w);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(marker.to_string(), Style::default().fg(theme::CYAN)),
                    Span::styled(format!(" {badge} "), Style::default().fg(theme::BLUE)),
                    Span::styled(
                        text,
                        Style::default().fg(theme::FG).add_modifier(if selected {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                    ),
                ]))
                .style(Style::default().bg(bed)),
                Rect::new(inner.x, ry, inner.width, 1),
            );
        }
    }

    /// Render the `/image` viewer frame: a full-screen takeover with a title
    /// bar (filename only) and an empty body. The body rect is stored
    /// in `image_body`; the actual pixels are drawn AFTER this frame paints, by
    /// the kitty emission in `run` (ratatui doesn't model the image layer). For
    /// a non-kitty terminal or a non-PNG file, a centered note fills the body
    /// instead — the frame is honest about why there's no picture.
    fn draw_image_viewer(&mut self, frame: &mut ratatui::Frame) {
        let full = frame.area();
        frame.render_widget(
            Block::default().style(Style::default().bg(theme::BG_DARK)),
            full,
        );
        let Some(path) = self.image_view.clone() else {
            return;
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let name = truncate_cells(&name, full.width.saturating_sub(2) as usize);
        // Title bar.
        frame.render_widget(
            Paragraph::new(Line::from(vec![Span::styled(
                format!("  {name}"),
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            )]))
            .style(Style::default().bg(theme::BG_DARK)),
            Rect::new(full.x, full.y, full.width, 1),
        );
        // Body rect (below the title, small inset) — where the pixels go.
        let body = Rect::new(
            full.x + 1,
            full.y + 2,
            full.width.saturating_sub(2),
            full.height.saturating_sub(3),
        );
        self.image_body = body;

        // Honest note when we can't render pixels here.
        let note = if !kitty::supported() {
            Some("image preview needs a kitty-graphics terminal (kitty/ghostty/wezterm)")
        } else if !kitty::is_png(&path) {
            Some("inline preview supports PNG only")
        } else {
            None
        };
        if let Some(msg) = note {
            let y = body.y + body.height / 2;
            frame.render_widget(
                Paragraph::new(Span::styled(msg, Style::default().fg(theme::YELLOW)))
                    .style(Style::default().bg(theme::BG_DARK)),
                Rect::new(body.x + 2, y, body.width.saturating_sub(4), 1),
            );
        }
    }

    /// Render the `/models` picker: a centered modal listing the daemon's live
    /// registry grouped by provider — ready providers first, not-ready ones
    /// greyed with the reason — plus the thinking-level control in the footer.
    fn draw_models(&mut self, frame: &mut ratatui::Frame) {
        use ratatui::widgets::{Block, Borders, Clear};
        let full = frame.area();
        let width = 64u16.min(full.width.saturating_sub(4));
        let height = full.height.saturating_sub(4).clamp(8, 34);
        let x = full.x + (full.width.saturating_sub(width)) / 2;
        let y = full.y + (full.height.saturating_sub(height)) / 2;
        let area = Rect::new(x, y, width, height);

        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::EDGE).bg(theme::SLATE))
            .style(Style::default().bg(theme::SLATE))
            .title(Span::styled(
                if self.models_show_all {
                    " MODELS · a show fewer "
                } else {
                    " MODELS · a show all "
                },
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.models_hit.clear();
        if inner.width == 0 || inner.height < 3 {
            return;
        }

        if let Some(form) = &self.models_pull_form {
            form.draw(frame, inner);
            return;
        }
        let add = self.models_add_position();
        if self.models_loading || (self.models_entries.is_empty() && add.is_none()) {
            let msg = if self.models_loading {
                "loading registry…"
            } else {
                self.models_load_notice
                    .as_deref()
                    .unwrap_or("no models to display")
            };
            frame.render_widget(
                Paragraph::new(Span::styled(msg, Style::default().fg(theme::COMMENT)))
                    .style(Style::default().bg(theme::SLATE)),
                Rect::new(inner.x + 1, inner.y + 1, inner.width.saturating_sub(2), 1),
            );
            return;
        }

        // Flatten to display rows: a provider header before each provider run
        // (entries arrive ready-first — see `order_models`). `None` = header row, `Some(i)` = entry row.
        let mut rows: Vec<Option<usize>> = Vec::new();
        let mut last: Option<(&str, bool)> = None;
        for (i, e) in self.models_entries.iter().enumerate() {
            let heading = if e.group.is_empty() {
                e.provider.as_str()
            } else {
                e.group.as_str()
            };
            if last != Some((heading, e.ready)) {
                rows.push(None);
                last = Some((heading, e.ready));
            }
            rows.push(Some(i));
        }

        let add_index = self.models_entries.len();
        if let Some(position) = add {
            let has_local = self
                .models_entries
                .iter()
                .any(|entry| entry.group == "Local");
            if has_local && position < add_index {
                let next = rows
                    .iter()
                    .position(|row| *row == Some(position))
                    .unwrap_or(rows.len());
                rows.insert(next.saturating_sub(1), Some(add_index));
            } else {
                if !has_local {
                    rows.push(None);
                }
                rows.push(Some(add_index));
            }
        }

        // Scroll the flattened rows so the selected entry stays visible.
        let footer = self
            .models_load_confirm
            .as_ref()
            .map(|(_, warning)| warning)
            .or(self.models_load_notice.as_ref())
            .cloned()
            .unwrap_or_else(|| {
                let facts = self
                    .models_entries
                    .get(self.models_sel)
                    .map(model_facts)
                    .unwrap_or_default();
                format!(
                    "{facts} thinking: {}  ·  l load",
                    thinking_label(self.staged_model_thinking())
                )
            });
        let footer = Paragraph::new(footer)
            .wrap(ratatui::widgets::Wrap { trim: true })
            .style(Style::default().fg(theme::CYAN).bg(theme::SLATE));
        let footer_h = footer
            .line_count(inner.width)
            .min(usize::from(inner.height - 1)) as u16;
        let view_h = usize::from(inner.height - footer_h);
        let sel_row = rows
            .iter()
            .position(|r| *r == Some(self.models_sel))
            .unwrap_or(0);
        let scroll = sel_row
            .saturating_sub(view_h.saturating_sub(1))
            .min(rows.len().saturating_sub(view_h));

        for (vi, row) in rows.iter().enumerate().skip(scroll).take(view_h) {
            let ry = inner.y + (vi - scroll) as u16;
            match row {
                None => {
                    // Provider header for the run that starts on the next row.
                    let (prov, ready) = rows[vi..]
                        .iter()
                        .find_map(|r| *r)
                        .and_then(|i| self.models_entries.get(i))
                        .map(|e| {
                            let heading = if e.group.is_empty() {
                                &e.provider
                            } else {
                                &e.group
                            };
                            (heading.clone(), e.ready)
                        })
                        .unwrap_or_else(|| ("Local".into(), true));
                    let style = if ready {
                        Style::default()
                            .fg(theme::BLUE)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme::COMMENT)
                    };
                    let tag = if ready { "" } else { " (no credential)" };
                    frame.render_widget(
                        Paragraph::new(Span::styled(format!("{prov}{tag}"), style))
                            .style(Style::default().bg(theme::SLATE)),
                        Rect::new(inner.x, ry, inner.width, 1),
                    );
                }
                Some(i) if *i == add_index => {
                    let selected = self.models_sel == *i;
                    let marker = if selected { g("▎", "|") } else { " " };
                    let mut text = self.models_pull_text.as_deref().unwrap_or("+ Add model…");
                    let cancels = format!("{text}  · x cancels");
                    if selected && self.models_pull_job.is_some() {
                        text = &cancels;
                    }
                    let bed = if selected { theme::BG_HL } else { theme::SLATE };
                    let rect = Rect::new(inner.x, ry, inner.width, 1);
                    frame.render_widget(
                        Paragraph::new(format!("{marker} {text}"))
                            .style(Style::default().fg(theme::CYAN).bg(bed)),
                        rect,
                    );
                    self.models_hit.push((rect, *i));
                }
                Some(i) => {
                    let e = &self.models_entries[*i];
                    let selected = *i == self.models_sel;
                    let active = self
                        .model_override
                        .as_deref()
                        .is_some_and(|id| crate::shell::client::model_routes_match(id, &e.id))
                        || (self.model_override.is_none()
                            && crate::shell::client::model_routes_match(
                                &e.id,
                                &self.models_current,
                            ));
                    let bed = if selected { theme::BG_HL } else { theme::SLATE };
                    let marker = if selected { g("▎", "|") } else { " " };
                    let dot = if active { g("● ", "* ") } else { "  " };
                    let fg = if e.ready { theme::FG } else { theme::COMMENT };
                    let local = if e.local.is_some()
                        && self.models_preloads.contains_key(&model_preload_route(e))
                    {
                        vec![Span::styled(
                            "  ◌ loading…",
                            Style::default().fg(theme::COMMENT),
                        )]
                    } else {
                        e.local.as_ref().map(local_model_status).unwrap_or_default()
                    };
                    let status_width = local.iter().map(Span::width).sum::<usize>();
                    let prefix = format!("{marker} {dot}");
                    let label_width =
                        usize::from(inner.width).saturating_sub(prefix.width() + status_width);
                    let label = if local.is_empty() {
                        e.label.clone()
                    } else {
                        super::panel::fit_cells(&e.label, label_width)
                    };
                    let left = format!("{prefix}{label}");
                    let pad = usize::from(inner.width)
                        .saturating_sub(left.width() + status_width + e.id.width() + 1);
                    let label_style = Style::default().fg(fg);
                    let label_style = if selected {
                        label_style.add_modifier(Modifier::BOLD)
                    } else {
                        label_style
                    };
                    let mut spans = vec![Span::styled(left, label_style)];
                    spans.extend(local);
                    spans.push(Span::raw(
                        " ".repeat(pad.max(usize::from(status_width > 0))),
                    ));
                    spans.push(Span::styled(
                        e.id.clone(),
                        Style::default().fg(theme::COMMENT),
                    ));
                    frame.render_widget(
                        Paragraph::new(Line::from(spans)).style(Style::default().bg(bed)),
                        Rect::new(inner.x, ry, inner.width, 1),
                    );
                    self.models_hit
                        .push((Rect::new(inner.x, ry, inner.width, 1), *i));
                }
            }
        }

        frame.render_widget(
            footer,
            Rect::new(
                inner.x,
                inner.y + inner.height - footer_h,
                inner.width,
                footer_h,
            ),
        );
    }
    fn draw_permissions(&mut self, frame: &mut ratatui::Frame) {
        use ratatui::widgets::{Block, Borders, Clear, Wrap};

        self.permissions_hit.clear();
        let full = frame.area();
        let width = 74u16.min(full.width.saturating_sub(4));
        let height = 15u16.min(full.height.saturating_sub(2));
        if width < 24 || height < 8 {
            return;
        }
        let area = Rect::new(
            full.x + (full.width.saturating_sub(width)) / 2,
            full.y + (full.height.saturating_sub(height)) / 2,
            width,
            height,
        );

        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::EDGE).bg(theme::SLATE))
            .style(Style::default().bg(theme::SLATE))
            .title(Span::styled(
                " PERMISSIONS ",
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        for (index, (mode, label, description)) in PERMISSION_OPTIONS.iter().enumerate() {
            let y = inner.y + index as u16 * 3;
            if y >= inner.bottom() {
                break;
            }
            let row = Rect::new(inner.x, y, inner.width, 3.min(inner.bottom() - y));
            self.permissions_hit.push((row, index));
            let selected = index == self.permissions_sel;
            let bed = if selected { theme::BG_HL } else { theme::SLATE };
            frame.render_widget(Block::default().style(Style::default().bg(bed)), row);

            let marker = if selected { g("▎", ">") } else { " " };
            let current = if self.permissions_effective == Some(*mode) {
                "  current"
            } else {
                ""
            };
            let label =
                truncate_cells(&format!(" {marker} {label}{current}"), inner.width as usize);
            frame.render_widget(
                Paragraph::new(Span::styled(
                    label,
                    Style::default()
                        .fg(if selected { theme::FG } else { theme::COMMENT })
                        .add_modifier(if selected {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ))
                .style(Style::default().bg(bed)),
                Rect::new(row.x, row.y, row.width, 1),
            );
            if row.height > 1 {
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        format!("    {description}"),
                        Style::default().fg(theme::COMMENT),
                    ))
                    .wrap(Wrap { trim: true })
                    .style(Style::default().bg(bed)),
                    Rect::new(row.x, row.y + 1, row.width, row.height - 1),
                );
            }
        }

        let footer = if self.permissions_loading {
            " loading current policy…"
        } else if self.permissions_saving {
            " saving…"
        } else if self.permissions_env_override.is_some() {
            " OCEAN_YOLO overrides the saved choice"
        } else {
            ""
        };
        if !footer.is_empty() && inner.height > 0 {
            frame.render_widget(
                Paragraph::new(Span::styled(footer, Style::default().fg(theme::CYAN)))
                    .style(Style::default().bg(theme::SLATE)),
                Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
            );
        }
    }

    /// Build the `/providers` rows from the static [`PROVIDER_TABLE`], computing
    /// each row's status from the process env (first hit wins) then the Ocean
    /// auth file (oauth block presence/expiry, or `api_key`). Read from the
    /// main thread at open time and after an inline save — the auth file is
    /// tiny, so the cost is negligible.
    fn build_provider_rows() -> Vec<ProviderRow> {
        let auth_json = ocean_providers::ProviderEnv::from_process()
            .auth_file
            .filter(|p| p.exists())
            .and_then(|p| std::fs::read(&p).ok())
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
        PROVIDER_TABLE
            .iter()
            .map(|(section, label, block_key, env_vars)| ProviderRow {
                section: *section,
                label,
                block_key,
                env_vars,
                status: provider_status(block_key, env_vars, &auth_json),
            })
            .collect()
    }

    /// Recompute the chat welcome provider line from current auth file +
    /// process env state. Call after any auth-state mutation (API key save,
    /// OAuth login completion) so the empty-state message changes immediately
    /// without restarting the TUI.
    fn refresh_welcome_provider_line(&mut self) {
        let n_configured = Self::build_provider_rows()
            .iter()
            .filter(|r| r.section == ProviderSection::Agent && r.status != "not configured")
            .count();
        // Terse configuration condition ONLY when nothing is configured.
        // Configured credentials are never claimed as runtime readiness
        // (`ready · N providers` was a false health signal).
        self.chat.welcome_provider_line = if n_configured == 0 {
            Some("provider configuration required".into())
        } else {
            None
        };
    }

    /// Drive the `/providers` popup. List mode: ↑/↓ move, ⏎ triggers OAuth
    /// login (closes the popup, reuses the existing `/login` flow) or enters
    /// inline API-key entry. Key-entry mode: type/paste, ⏎ saves via
    /// [`ocean_oauth::store_api_key`] + refreshes the row, Esc cancels back to
    /// the list. Esc/q in the list closes the popup.
    fn providers_key(&mut self, k: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode;
        match &mut self.providers_mode {
            ProvidersMode::KeyEntry { block_key, buffer } => {
                let block_key = block_key.clone();
                match k.code {
                    KeyCode::Esc => self.providers_mode = ProvidersMode::List,
                    KeyCode::Enter => {
                        let key = buffer.clone();
                        match ocean_oauth::store_api_key(&block_key, &key, None) {
                            Ok(path) => {
                                self.set_notice(format!(
                                    "{} key saved to {}",
                                    block_key,
                                    path.display()
                                ));
                                self.providers_mode = ProvidersMode::List;
                                // Refresh only the saved row's status in place.
                                if let Some(row) = self
                                    .providers_rows
                                    .iter_mut()
                                    .find(|r| r.block_key == block_key)
                                {
                                    let auth_json = ocean_providers::ProviderEnv::from_process()
                                        .auth_file
                                        .filter(|p| p.exists())
                                        .and_then(|p| std::fs::read(&p).ok())
                                        .and_then(|b| {
                                            serde_json::from_slice::<serde_json::Value>(&b).ok()
                                        });
                                    row.status =
                                        provider_status(row.block_key, row.env_vars, &auth_json);
                                }
                                // The welcome empty-state provider line must also
                                // update immediately — no restart needed.
                                self.refresh_welcome_provider_line();
                            }
                            Err(e) => self.set_notice(format!("save failed: {e}")),
                        }
                    }
                    KeyCode::Backspace => {
                        buffer.pop();
                    }
                    // Paste arrives as a raw char stream on macOS Terminal, so
                    // no explicit Ctrl+V handler is needed.
                    KeyCode::Char(c) => buffer.push(c),
                    _ => {}
                }
            }
            ProvidersMode::List => {
                let count = self.providers_rows.len();
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => self.providers_open = false,
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.providers_sel = self.providers_sel.saturating_sub(1);
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if count > 0 {
                            self.providers_sel = (self.providers_sel + 1).min(count - 1);
                        }
                    }
                    KeyCode::Enter => {
                        let Some(row) = self.providers_rows.get(self.providers_sel).cloned() else {
                            return;
                        };
                        if let Some(command) =
                            row.is_cli().then(|| row.cli_login_command()).flatten()
                        {
                            // The CLI owns this login; Ocean can only probe it.
                            self.providers_open = false;
                            self.set_notice(format!(
                                "{label} signs in through its own CLI — run `{command}` in a terminal, then reopen /providers",
                                label = row.label
                            ));
                        } else if row.is_oauth() {
                            // Dispatch the existing OAuth flow and close the
                            // popup so the in-flight guard + status wiring runs
                            // exactly as a `/login <target>` would.
                            let target = match row.block_key {
                                "claude-code" => LoginTarget::Claude(None),
                                "openai-chatgpt" => LoginTarget::ChatGptPlan(None),
                                _ => LoginTarget::Codex(None),
                            };
                            self.providers_open = false;
                            self.dispatch(Action::Login(target));
                        } else {
                            self.providers_mode = ProvidersMode::KeyEntry {
                                block_key: row.block_key.to_string(),
                                buffer: String::new(),
                            };
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Render the `/providers` popup: a centered modal mirroring the settings
    /// overlay — one row per provider with a live auth status, plus an inline
    /// masked-key entry field when a row is being edited.
    fn draw_providers(&mut self, frame: &mut ratatui::Frame) {
        use ratatui::widgets::{Block, Borders, Clear};
        let full = frame.area();
        let section_count = self
            .providers_rows
            .iter()
            .map(|row| row.section)
            .collect::<HashSet<_>>()
            .len() as u16;
        let rows = self.providers_rows.len().max(1) as u16 + section_count;
        let width = 68u16.min(full.width.saturating_sub(4));
        // credential rows + category headers + title/footer; a touch more room
        // in key-entry mode.
        let base = rows + 5;
        let height = (if matches!(self.providers_mode, ProvidersMode::KeyEntry { .. }) {
            base + 2
        } else {
            base
        })
        .clamp(10, full.height.saturating_sub(2));
        let x = full.x + (full.width.saturating_sub(width)) / 2;
        let y = full.y + (full.height.saturating_sub(height)) / 2;
        let area = Rect::new(x, y, width, height);

        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::EDGE).bg(theme::SLATE))
            .style(Style::default().bg(theme::SLATE))
            .title(Span::styled(
                " LOGIN — AGENT + VOICE ",
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        match &self.providers_mode {
            ProvidersMode::KeyEntry { block_key, buffer } => {
                let label = self
                    .providers_rows
                    .iter()
                    .find(|r| r.block_key == block_key.as_str())
                    .map(|r| r.label)
                    .unwrap_or(block_key);
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        format!(" paste {label} API key "),
                        Style::default().fg(theme::FG),
                    ))
                    .style(Style::default().bg(theme::SLATE)),
                    Rect::new(inner.x, inner.y, inner.width, 1),
                );
                let masked = "•".repeat(buffer.chars().count());
                let cursor = g("▎", "|");
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        format!(" {masked}{cursor}"),
                        Style::default().fg(theme::GREEN),
                    ))
                    .style(Style::default().bg(theme::BG_HL)),
                    Rect::new(inner.x, inner.y + 2, inner.width, 1),
                );
            }
            ProvidersMode::List => {
                enum LoginRow<'a> {
                    Header(ProviderSection),
                    Provider(usize, &'a ProviderRow),
                }
                let mut login_rows = Vec::with_capacity(self.providers_rows.len() + 2);
                let mut last_section = None;
                for (index, row) in self.providers_rows.iter().enumerate() {
                    if last_section != Some(row.section) {
                        login_rows.push(LoginRow::Header(row.section));
                        last_section = Some(row.section);
                    }
                    login_rows.push(LoginRow::Provider(index, row));
                }
                let selected_row = login_rows
                    .iter()
                    .position(|row| {
                        matches!(row, LoginRow::Provider(index, _) if *index == self.providers_sel)
                    })
                    .unwrap_or(0);
                let visible = inner.height as usize;
                let start = selection_window_start(selected_row, login_rows.len(), visible);

                for (slot, login_row) in login_rows.iter().skip(start).take(visible).enumerate() {
                    let rect = Rect::new(inner.x, inner.y + slot as u16, inner.width, 1);
                    match login_row {
                        LoginRow::Header(section) => {
                            frame.render_widget(
                                Paragraph::new(Span::styled(
                                    format!(" {} ", section.label()),
                                    Style::default()
                                        .fg(theme::CYAN)
                                        .add_modifier(Modifier::BOLD),
                                ))
                                .style(Style::default().bg(theme::SLATE)),
                                rect,
                            );
                        }
                        LoginRow::Provider(i, row) => {
                            let selected = *i == self.providers_sel;
                            let bed = if selected { theme::BG_HL } else { theme::SLATE };
                            let marker = if selected { g("▎", "|") } else { " " };
                            let left = format!(" {marker} {}", row.label);
                            let status_fg = if provider_status_is_ok(&row.status) {
                                theme::GREEN
                            } else if row.status == "oauth expired" {
                                theme::CYAN
                            } else if row.status == "cli out of credit" {
                                theme::YELLOW
                            } else {
                                theme::COMMENT
                            };
                            let value =
                                Span::styled(row.status.clone(), Style::default().fg(status_fg));
                            let pad = (inner.width as usize).saturating_sub(
                                left.chars().count() + value.content.chars().count() + 1,
                            );
                            frame.render_widget(
                                Paragraph::new(Line::from(vec![
                                    Span::styled(
                                        left,
                                        if selected {
                                            Style::default()
                                                .fg(theme::FG)
                                                .add_modifier(Modifier::BOLD)
                                        } else {
                                            Style::default().fg(theme::FG)
                                        },
                                    ),
                                    Span::raw(" ".repeat(pad)),
                                    value,
                                ]))
                                .style(Style::default().bg(bed)),
                                rect,
                            );
                        }
                    }
                }
            }
        }
    }

    fn draw_launch(&mut self, frame: &mut ratatui::Frame) {
        use ratatui::widgets::{Block, Borders, Clear};
        self.launch_hit.clear();
        let full = frame.area();
        let width = 56u16.min(full.width.saturating_sub(4));
        let height = 9u16.min(full.height.saturating_sub(2));
        let area = Rect::new(
            full.x + (full.width.saturating_sub(width)) / 2,
            full.y + (full.height.saturating_sub(height)) / 2,
            width,
            height,
        );
        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::EDGE).bg(theme::SLATE))
            .style(Style::default().bg(theme::SLATE))
            .title(Span::styled(
                " OCEAN ",
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let cwd = sanitize_line(
            &std::path::Path::new(&self.workspace_root)
                .display()
                .to_string(),
        );
        let rows = [
            format!("+ new in {cwd}"),
            "resume session".into(),
            "editor".into(),
            "open graph".into(),
        ];
        let visible = inner.height.saturating_sub(1) as usize;
        let start = selection_window_start(self.launch_sel, rows.len(), visible);
        for (slot, (index, label)) in rows
            .iter()
            .enumerate()
            .skip(start)
            .take(visible)
            .enumerate()
        {
            let selected = index == self.launch_sel;
            let marker = if selected { g("▎", ">") } else { " " };
            let label = truncate_cells(&format!("{marker} {label}"), inner.width as usize);
            let rect = Rect::new(inner.x, inner.y + slot as u16, inner.width, 1);
            frame.render_widget(
                Paragraph::new(Span::styled(
                    label,
                    Style::default()
                        .fg(if selected { theme::FG } else { theme::COMMENT })
                        .add_modifier(if selected {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ))
                .style(Style::default().bg(if selected {
                    theme::BG_HL
                } else {
                    theme::SLATE
                })),
                rect,
            );
            self.launch_hit.push((rect, index));
        }
        let footer_y = inner.y + inner.height.saturating_sub(1);
        frame.render_widget(
            Paragraph::new(Span::styled(
                " ↑↓ select · enter open · esc chat ",
                Style::default().fg(theme::COMMENT),
            ))
            .style(Style::default().bg(theme::SLATE)),
            Rect::new(inner.x, footer_y, inner.width, 1),
        );
    }

    fn resume_overlay_title(&self) -> String {
        let mut title = String::from(" RESUME SESSION");
        if self.resume_show_all {
            title.push_str(" / all");
        }
        if self.resume_fallback_global {
            title.push_str(" / recent");
        }
        if !self.resume_show_all {
            if let Some(hidden) = self.resume_hidden.summary() {
                title.push_str(" / ");
                title.push_str(&hidden);
            }
        }
        title.push(' ');
        title
    }

    fn draw_resume(&mut self, frame: &mut ratatui::Frame) {
        use ratatui::widgets::{Block, Borders, Clear};
        self.resume_hit.clear();
        let full = frame.area();
        let width = 76u16.min(full.width.saturating_sub(4));
        let height = 18u16.min(full.height.saturating_sub(2));
        let area = Rect::new(
            full.x + (full.width.saturating_sub(width)) / 2,
            full.y + (full.height.saturating_sub(height)) / 2,
            width,
            height,
        );
        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::EDGE).bg(theme::SLATE))
            .style(Style::default().bg(theme::SLATE))
            .title(Span::styled(
                self.resume_overlay_title(),
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" filter ", Style::default().fg(theme::COMMENT)),
                Span::styled(
                    format!("{}{}", self.resume_query, g("▏", "_")),
                    Style::default().fg(theme::FG),
                ),
            ]))
            .style(Style::default().bg(theme::BG_HL)),
            Rect::new(inner.x, inner.y, inner.width, 1),
        );
        let list_top = inner.y + 1;
        if self.resume_sessions.is_empty() {
            if inner.height >= 2 {
                let message = if self.resume_loading {
                    " loading sessions… "
                } else if self.resume_fallback_global {
                    " no resumable Ocean sessions "
                } else {
                    " no resumable Ocean sessions in this workspace "
                };
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        truncate_cells(message, inner.width as usize),
                        Style::default().fg(theme::COMMENT),
                    ))
                    .style(Style::default().bg(theme::SLATE)),
                    Rect::new(inner.x, list_top, inner.width, 1),
                );
            }
        } else {
            let visible = inner.height.saturating_sub(2) as usize;
            // Own the painted rows before touching `resume_hit`. `resume_filtered`
            // borrows `self`, so the hit list cannot be filled inside that loop.
            let show_all = self.resume_show_all;
            let rows: Vec<(usize, String, String, String, String)> = {
                let filtered = self.resume_filtered();
                if filtered.is_empty() || visible == 0 {
                    Vec::new()
                } else {
                    let start = selection_window_start(self.resume_sel, filtered.len(), visible);
                    let home = Self::home_dir();
                    filtered
                        .iter()
                        .enumerate()
                        .skip(start)
                        .take(visible)
                        .map(|(index, session)| {
                            (
                                index,
                                sanitize_line(&session.title),
                                if show_all {
                                    sanitize_line(&crate::shell::sessions::session_row_tag(session))
                                } else {
                                    String::new()
                                },
                                sanitize_line(&crate::shell::sessions::short_cwd(
                                    &session.cwd,
                                    Some(home.as_path()),
                                )),
                                sanitize_line(&crate::shell::sessions::ago(session.updated_ms)),
                            )
                        })
                        .collect()
                }
            };
            if rows.is_empty() && self.resume_filtered().is_empty() {
                if inner.height >= 2 {
                    frame.render_widget(
                        Paragraph::new(Span::styled(
                            truncate_cells(" no matching sessions ", inner.width as usize),
                            Style::default().fg(theme::COMMENT),
                        ))
                        .style(Style::default().bg(theme::SLATE)),
                        Rect::new(inner.x, list_top, inner.width, 1),
                    );
                }
            } else {
                for (slot, (index, title, tag, cwd, age)) in rows.into_iter().enumerate() {
                    let selected = index == self.resume_sel;
                    let marker = if selected { g("▎", ">") } else { " " };
                    // Title stays first so a narrow terminal still shows it after truncation.
                    let tag = if tag.is_empty() {
                        String::new()
                    } else {
                        format!("[{tag}]  ")
                    };
                    let label = truncate_cells(
                        &format!("{marker} {title}  {tag}{cwd}  {age}"),
                        inner.width as usize,
                    );
                    let rect = Rect::new(inner.x, list_top + slot as u16, inner.width, 1);
                    frame.render_widget(
                        Paragraph::new(Span::styled(
                            label,
                            Style::default()
                                .fg(if selected { theme::FG } else { theme::COMMENT })
                                .add_modifier(if selected {
                                    Modifier::BOLD
                                } else {
                                    Modifier::empty()
                                }),
                        ))
                        .style(Style::default().bg(if selected {
                            theme::BG_HL
                        } else {
                            theme::SLATE
                        })),
                        rect,
                    );
                    self.resume_hit.push((rect, index));
                }
            }
        }
        let footer_y = inner.y + inner.height.saturating_sub(1);
        let hint = if self.resume_show_all {
            " ↑↓ select · enter resume · ^r refresh · ^a interactive · esc back "
        } else {
            " ↑↓ select · enter resume · ^r refresh · ^a all · esc back "
        };
        frame.render_widget(
            Paragraph::new(Span::styled(hint, Style::default().fg(theme::COMMENT)))
                .style(Style::default().bg(theme::SLATE)),
            Rect::new(inner.x, footer_y, inner.width, 1),
        );
    }

    fn draw_settings(&mut self, frame: &mut ratatui::Frame) {
        use ratatui::widgets::{Block, Borders, Clear};
        let full = frame.area();
        let width = 56u16.min(full.width.saturating_sub(4));
        let height = 14u16.min(full.height.saturating_sub(2));
        let x = full.x + (full.width.saturating_sub(width)) / 2;
        let y = full.y + (full.height.saturating_sub(height)) / 2;
        let area = Rect::new(x, y, width, height);

        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::EDGE).bg(theme::SLATE))
            .style(Style::default().bg(theme::SLATE))
            .title(Span::styled(
                " SETTINGS ",
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        let pill = |on: bool| {
            if on {
                Span::styled(
                    format!("{} on ", g("●", "*")),
                    Style::default().fg(theme::GREEN),
                )
            } else {
                Span::styled(
                    format!("{} off", g("○", "o")),
                    Style::default().fg(theme::COMMENT),
                )
            }
        };
        let rows: Vec<(String, Span)> = vec![
            ("sessions rail".into(), pill(self.show_sessions)),
            ("file tree".into(), pill(self.show_tree)),
            ("terminal dock".into(), pill(self.show_term)),
            (
                "terminal height".into(),
                Span::styled(
                    format!("{} rows", self.term_h),
                    Style::default().fg(theme::CYAN),
                ),
            ),
            (
                "tool cards expanded".into(),
                pill(self.chat.tools_expanded()),
            ),
        ];
        for (i, (label, value)) in rows.iter().enumerate() {
            let selected = i == self.settings_sel;
            let bed = if selected { theme::BG_HL } else { theme::SLATE };
            let marker = if selected { g("▎", "|") } else { " " };
            let left = format!("{marker} {label}");
            let pad = (inner.width as usize)
                .saturating_sub(left.chars().count() + value.content.chars().count() + 1);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(left, {
                        let s = Style::default().fg(theme::FG);
                        if selected {
                            s.add_modifier(Modifier::BOLD)
                        } else {
                            s
                        }
                    }),
                    Span::raw(" ".repeat(pad)),
                    value.clone(),
                ]))
                .style(Style::default().bg(bed)),
                Rect::new(inner.x, inner.y + i as u16, inner.width, 1),
            );
        }

        // Read-only info section.
        let model = self
            .model_override
            .clone()
            .unwrap_or_else(|| "daemon default".into());
        let session = self
            .session_id
            .map(|id| format!("{:.8}", id.0.to_string()))
            .unwrap_or_else(|| "none (fresh)".into());
        let project = std::path::Path::new(&self.workspace_root)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.workspace_root.clone());
        let info = [
            format!("model    {model}"),
            format!("session  {session}"),
            format!("project  {project}"),
        ];
        let info_y = inner.y + rows.len() as u16 + 1;
        for (i, line) in info.iter().enumerate() {
            let yy = info_y + i as u16;
            if yy >= inner.y + inner.height.saturating_sub(1) {
                break;
            }
            frame.render_widget(
                Paragraph::new(Span::styled(
                    format!("   {line}"),
                    Style::default().fg(theme::COMMENT),
                ))
                .style(Style::default().bg(theme::SLATE)),
                Rect::new(inner.x, yy, inner.width, 1),
            );
        }
    }

    /// Grow (+) or shrink (−) the terminal dock by `delta` rows, clamped so the
    /// dock stays ≥ MIN_TERM_H and the main surface keeps ≥ MIN_CENTER_H.
    fn resize_term(&mut self, delta: i16) {
        let max = max_term_h(self.r_center_col.height) as i16;
        self.term_h = (self.term_h as i16 + delta).clamp(MIN_TERM_H as i16, max) as u16;
    }

    /// Innermost content-pane rect containing `pos`, or `None` when the point
    /// is on a title/status/breadcrumb row, a splitter, or outside every pane.
    /// Used to arm pane-scoped text selection: a `Down` outside any content
    /// pane arms nothing (and lets the click fall through to buttons/splitter
    /// grabs). The four content rects are pairwise disjoint, so order is only
    /// by routing precedence.
    fn pane_rect_at(&self, pos: (u16, u16)) -> Option<Rect> {
        [
            self.r_sessions,
            self.r_tree,
            self.r_tray,
            self.r_term,
            self.r_center,
        ]
        .into_iter()
        .find(|&rect| rect_has(rect, pos))
    }

    fn selection_space(&self, rect: Rect) -> SelectionSpace {
        if rect != self.r_center {
            SelectionSpace::Screen
        } else {
            match self.center {
                Center::Chat => SelectionSpace::Chat,
                Center::Editor if self.editor.has_tabs() => SelectionSpace::Editor,
                Center::Editor | Center::Graph | Center::WorkflowGraph | Center::Board => {
                    SelectionSpace::Screen
                }
            }
        }
    }

    fn selection_columns(&self, rect: Rect) -> (u16, u16) {
        if self.selection_space == SelectionSpace::Editor {
            self.editor
                .selection_columns()
                .unwrap_or((rect.x, rect.right().saturating_sub(1)))
        } else {
            (rect.x, rect.right().saturating_sub(1))
        }
    }

    fn selection_point(&self, pos: (u16, u16), rect: Rect, space: SelectionSpace) -> (u16, usize) {
        let pos = clamp_pos(pos, rect);
        let stable_row = match space {
            SelectionSpace::Chat => self.chat.nearest_transcript_row(pos.1),
            SelectionSpace::Editor => self.editor.nearest_selection_row(pos.1),
            SelectionSpace::Screen => None,
        };
        let (left, right) = if space == SelectionSpace::Editor {
            self.editor
                .selection_columns()
                .unwrap_or((rect.x, rect.right().saturating_sub(1)))
        } else {
            (rect.x, rect.right().saturating_sub(1))
        };
        (
            pos.0.clamp(left, right),
            stable_row.unwrap_or_else(|| usize::from(pos.1)),
        )
    }

    fn apply_focus(&mut self) {
        self.rail.focused = self.focus == Focus::Sessions;
        self.tree.focused =
            self.focus == Focus::Tree && self.right_rail_mode == RightRailMode::Files;
        self.pty.focused = self.focus == Focus::Term;
        let center = self.focus == Focus::Center;
        self.chat.focused = center && self.center == Center::Chat;
        self.editor.focused = center && self.center == Center::Editor;
        self.graph.focused = center && self.center == Center::Graph;
        self.board.focused = center && self.center == Center::Board;
        self.usage.focused =
            self.focus == Focus::Tree && self.right_rail_mode == RightRailMode::Usage;
        self.flow.focused =
            self.focus == Focus::Tree && self.right_rail_mode == RightRailMode::Flow;
        self.workflow_graph.focused = center && self.center == Center::WorkflowGraph;
    }

    fn clear_compact_hold(&mut self) {
        self.compacting_session = None;
        self.compact_refresh_required = false;
        self.compact_request_in_flight = false;
        self.compact_invalidation_pending = false;
        self.compact_notices.clear();
    }

    /// The chat shows what the daemon has now.
    fn end_compact(&mut self) {
        for line in self.compact_notices.lines() {
            self.chat.push_line(line);
        }
        self.clear_compact_hold();
    }

    fn compact_completion_matches(
        &self,
        session_id: AgentSessionId,
        binding_generation: u64,
        operation_generation: u64,
    ) -> bool {
        self.compacting_session == Some(session_id)
            && self.compact_binding_generation == binding_generation
            && self.compact_operation_generation == operation_generation
    }

    fn handle_session_invalidation(
        &mut self,
        session_id: AgentSessionId,
        binding_generation: u64,
        notice: &str,
    ) {
        if self.session_id != Some(session_id)
            || self.session_binding_generation != binding_generation
        {
            return;
        }
        // A typed replay reset or cross-surface session invalidation breaks the
        // event fence that proved this request target. Ordinary reconnects keep
        // it so Esc can still cancel the running turn.
        self.active_request_id = None;
        // A replay reset invalidates the request id, not an operator's pre-ACK
        // stop intent. Keep that intent armed while Chat still owns an active or
        // outcome-unknown submission; fenced idle installation clears it.
        if !self.chat.is_busy() {
            self.interrupt_pending = false;
        }
        if self.compact_request_in_flight
            && self.compacting_session == Some(session_id)
            && self.compact_binding_generation == binding_generation
        {
            // The daemon deliberately emits compact's invalidation while its
            // lease is still held. Do not race that lease with /sync or replace
            // the compact operation generation; defer a follow-up sync instead.
            self.stream_generation = self.stream_generation.wrapping_add(1);
            if let Some(task) = self.stream_task.take() {
                task.abort();
            }
            self.sessions_requiring_sync.insert(session_id);
            self.compact_invalidation_pending = true;
            self.set_notice("session changed during compaction · waiting to synchronize…".into());
        } else {
            self.begin_compact_reload(session_id, binding_generation, notice);
        }
    }

    fn begin_compact_reload(
        &mut self,
        session_id: AgentSessionId,
        binding_generation: u64,
        notice: &str,
    ) {
        if self.session_id != Some(session_id)
            || self.session_binding_generation != binding_generation
        {
            return;
        }
        self.stream_generation = self.stream_generation.wrapping_add(1);
        if let Some(task) = self.stream_task.take() {
            task.abort();
        }
        self.session_activity_probe_generation =
            self.session_activity_probe_generation.wrapping_add(1);
        self.sessions_requiring_sync.insert(session_id);
        self.compacting_session = Some(session_id);
        self.compact_refresh_required = false;
        self.compact_request_in_flight = false;
        self.compact_invalidation_pending = false;
        self.compact_binding_generation = binding_generation;
        self.compact_operation_generation = self.compact_operation_generation.wrapping_add(1);
        let operation_generation = self.compact_operation_generation;
        self.set_notice(notice.into());
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(Action::CompactReloadFinished {
                session_id,
                binding_generation,
                operation_generation,
                result: client.refresh_compacted_session(session_id).await,
            });
        });
    }

    /// Atomically replace visible history from a synchronized snapshot and
    /// restart the scoped stream strictly after its fence. Incrementing the
    /// stream generation before aborting rejects already-queued old envelopes.
    fn install_synchronized_session(
        &mut self,
        session_id: AgentSessionId,
        binding_generation: u64,
        snapshot: &ocean_core::SessionSyncSnapshot,
        fence: &ocean_core::SessionEventFence,
        window: Option<&ocean_core::SessionDetail>,
        retire_model_pin: bool,
    ) -> (bool, Option<Action>) {
        if self.session_id != Some(session_id)
            || self.session_binding_generation != binding_generation
            || snapshot.session_id != session_id.0
        {
            return (false, None);
        }
        let Some(event_id) = fence.event_id else {
            return (false, None);
        };
        self.stream_generation = self.stream_generation.wrapping_add(1);
        if let Some(task) = self.stream_task.take() {
            task.abort();
        }
        self.health.recover(HealthSource::Sse);
        let Ok(history) = crate::shell::sessions::history_from_sync_snapshot(snapshot) else {
            return (false, None);
        };
        let story = window.map_or_else(|| history.into(), Story::of_session);
        let route = crate::shell::client::model_route_id(&snapshot.model, Some(&snapshot.provider));
        let authority_applied =
            self.apply_authoritative_session_model(session_id, &route, snapshot.config_revision);
        let model_release_generation = (retire_model_pin && authority_applied)
            .then(|| {
                self.retire_matching_model_pin(session_id, &route, snapshot.config_revision, false)
            })
            .flatten();
        // A successful fenced snapshot proves the session is idle. Retire any
        // cancel target whose terminal event was missed before synchronization.
        self.active_request_id = None;
        self.pending_permission_submit = None;
        self.interrupt_pending = false;
        self.chat.load_synchronized_history(story);
        self.opening = Opening::Done;
        self.chat.resolve_interrupt_after_idle_sync();
        let model_follow_up = model_release_generation
            .and_then(|generation| self.chat.release_model_queued_prompt(generation));
        self.follow_after(session_id, event_id);
        self.sessions_requiring_sync.remove(&session_id);
        self.sessions_with_unknown_turn_outcome.remove(&session_id);
        (true, model_follow_up)
    }

    fn spawn_session_activity_probe(
        &mut self,
        session_id: AgentSessionId,
        binding_generation: u64,
        delay_ms: u64,
        after_busy_rejection: bool,
        active_was_observed: bool,
    ) {
        self.session_activity_probe_generation =
            self.session_activity_probe_generation.wrapping_add(1);
        let probe_generation = self.session_activity_probe_generation;
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        let opening = self.opening == Opening::Asked;
        tokio::spawn(async move {
            if delay_ms > 0 {
                // Let a concurrently queued TurnFinished win before asking for
                // an authoritative post-turn snapshot.
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            let result = if opening {
                client.open_session(session_id).await
            } else {
                client.refresh_compacted_session(session_id).await
            };
            let _ = tx.send(Action::SessionActivityProbeFinished {
                session_id,
                binding_generation,
                probe_generation,
                after_busy_rejection,
                active_was_observed,
                result,
            });
        });
    }

    fn stage_pending_images_for_submit(&mut self) -> Option<Vec<ocean_agent_sdk::TurnImage>> {
        self.in_flight_images = std::mem::take(&mut self.pending_images);
        (!self.in_flight_images.is_empty()).then(|| self.in_flight_images.clone())
    }

    fn claim_permission_token(&mut self, request_id: RequestId) {
        if let std::collections::hash_map::Entry::Vacant(slot) =
            self.decision_tokens.entry(request_id)
        {
            if let Some(submit) = self.pending_permission_submit.take() {
                slot.insert(submit.token);
                self.chat.turn_folders.insert(request_id, submit.folder);
                for (permission_id, decision) in submit.decisions {
                    if self
                        .pending_permissions
                        .get(&permission_id)
                        .is_some_and(|pending| pending.request_id == request_id)
                    {
                        let _ = self.actions_tx.send(decision);
                    }
                }
            }
        }
    }

    fn request_awaits_permission(&self, request_id: RequestId) -> bool {
        self.pending_permissions
            .values()
            .any(|pending| pending.request_id == request_id)
    }

    fn prune_deferred_permission_decisions(&mut self) {
        if let Some(submit) = self.pending_permission_submit.as_mut() {
            submit
                .decisions
                .retain(|id, _| self.pending_permissions.contains_key(id));
        }
    }

    fn track_permission(
        &mut self,
        permission_id: PermissionId,
        request_id: RequestId,
        person_required: bool,
    ) {
        let pending = PendingPermission {
            request_id,
            person_required,
        };
        let is_new = self
            .pending_permissions
            .insert(permission_id, pending)
            .is_none();
        // A replay or snapshot can include a different request in this session.
        // Use the known active request or let TurnAccepted bind the submit token.
        if self.active_request_id == Some(request_id) {
            self.claim_permission_token(request_id);
        }
        if !is_new {
            return;
        }
        if self.skip_all_requests.contains(&request_id) && !person_required {
            self.skip_permission(permission_id, pending);
        } else {
            self.call_somebody(permission_id, request_id);
        }
    }

    /// Whether this terminal started the turn, so that it can answer for it.
    fn started_here(&self, request_id: RequestId) -> bool {
        self.decision_tokens.contains_key(&request_id) || self.pending_permission_submit.is_some()
    }

    /// Allow one call because every approval is skipped.
    fn skip_permission(&self, permission_id: PermissionId, pending: PendingPermission) {
        if !pending.person_required {
            let _ = self.actions_tx.send(Action::PermissionDecided {
                permission_id,
                decision: PermissionDecision::Allow,
                by_person: false,
            });
        }
    }

    fn submit_turn(
        &mut self,
        submission_id: u64,
        prompt: String,
        project_command: Option<ocean_agent_sdk::ProjectCommandIntent>,
    ) {
        // A pre-submit resume probe may have captured a fence before this turn.
        // Its later completion must never replace the optimistic/user-visible
        // row or the newly admitted stream.
        self.session_activity_probe_generation =
            self.session_activity_probe_generation.wrapping_add(1);
        let client = self.client.clone();
        let tx = self.actions_tx.clone();
        let workspace = self.workspace_root.clone();
        // Hold the exact submitted attachments until admission certainty is
        // known: restore on definite rejection, discard on accept/unknown.
        let images = self.stage_pending_images_for_submit();
        let existing = self.session_id;
        let binding_generation = self.session_binding_generation;
        let model_id = self.model_override.clone();
        let thinking = self.thinking_override;
        let advisor = self.advisor_ctl.clone();
        // OCEAN-185: mint the per-turn permission secret before admission
        // assigns the daemon request id.
        let decision_token = ocean_core::mint_decision_token();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        self.pending_permission_submit = Some(PendingPermissionSubmit {
            token: decision_token.clone(),
            folder: super::sessions::short_cwd(Path::new(&workspace), home.as_deref()),
            decisions: HashMap::new(),
        });
        // Offshore mode (flag file ~/.config/offshore/mode, shared with the
        // offshore CLI): re-read per submit so toggles — from the legacy TUI's
        // /offshore command or the CLI — apply to the very next turn.
        let guidance = super::offshore::guidance(super::offshore::enabled());

        tokio::spawn(async move {
            // Both the session mint and the turn POST ride out a daemon blip.
            // The turn has an id of its own, so its request may go again until
            // the daemon answers. When no try got an answer, the result is
            // outcome-unknown and MUST NOT restore/replay the prompt.
            let retry_status = |what: &'static str, tx: mpsc::UnboundedSender<Action>| {
                move |attempt: usize, total: usize| {
                    let _ = tx.send(Action::Status(format!(
                        "daemon unreachable - retrying {what} {attempt}/{total}"
                    )));
                }
            };
            let session_id = match existing {
                Some(id) => id,
                None => {
                    let on_retry = retry_status("session", tx.clone());
                    match client
                        .create_agent_session_retrying(&workspace, model_id.as_deref(), on_retry)
                        .await
                    {
                        Ok(resp) => {
                            // The optional selected model was pinned atomically
                            // by session creation; there is no create→PATCH lost-
                            // acknowledgement window before this first turn.
                            // SessionBound → App::bind_session spawns the (single,
                            // self-healing) stream and holds its handle.
                            let _ = tx.send(Action::SessionBound(resp.session_id));
                            resp.session_id
                        }
                        Err(e) => {
                            let _ = tx.send(Action::TurnSendFailed {
                                submission_id,
                                prompt,
                                err: format!("session: {e}"),
                            });
                            return;
                        }
                    }
                }
            };
            let req = AgentTurnRequest {
                project_command,
                session_id: Some(session_id),
                prompt: prompt.clone(),
                cwd: workspace,
                guidance,
                project_id: None,
                client_type: Some("tui".into()),
                agent: None,
                require_named_agent: false,
                exact_model: false,
                role: None,
                thinking_level: thinking,
                model_id,
                images,
                decision_token: Some(decision_token),
                client_context: None,
                max_turns: None,
                advisor,
                message_id: Some(ocean_agent_sdk::AgentTurnId::new_v4()),
                ..Default::default()
            };
            let on_retry = retry_status("turn", tx.clone());
            match client.agent_turn_retrying(&req, on_retry).await {
                Ok(response) => {
                    let _ = tx.send(Action::TurnAccepted {
                        submission_id,
                        turn_id: response.turn_id,
                    });
                    let runs = matches!(
                        response.status,
                        AgentTurnStatus::Queued | AgentTurnStatus::Running
                    );
                    if !runs {
                        let _ = tx.send(Action::TurnEndedUnheard {
                            submission_id,
                            session_id,
                        });
                    }
                }
                Err(error) => {
                    let action = match error {
                        TurnSubmitError::DefinitelyUnsent(message)
                        | TurnSubmitError::Rejected(message) => Action::TurnSendFailed {
                            submission_id,
                            prompt,
                            err: format!("turn: {message}"),
                        },
                        TurnSubmitError::SessionBusy => Action::TurnSessionBusy {
                            submission_id,
                            session_id,
                            binding_generation,
                            prompt,
                        },
                        TurnSubmitError::OutcomeUnknown(message) => Action::TurnOutcomeUnknown {
                            submission_id,
                            session_id,
                            err: format!("turn: {message}"),
                        },
                    };
                    let _ = tx.send(action);
                }
            }
        });
    }

    // ── the CTRL frame ───────────────────────────────────────────────────────

    fn clear_frame_geometry(&mut self) {
        self.r_body = Rect::default();
        self.r_sessions = Rect::default();
        self.r_tree = Rect::default();
        self.r_tray = Rect::default();
        self.r_center = Rect::default();
        self.r_term = Rect::default();
        self.r_center_col = Rect::default();
        self.r_split_sessions = Rect::default();
        self.r_split_tree = Rect::default();
        self.r_split_term = Rect::default();
        self.r_split_tray = Rect::default();
        self.buttons.clear();
        self.launch_hit.clear();
        self.resume_hit.clear();
        self.models_hit.clear();
        self.advisor_hit.clear();
        self.sel_press = None;
        self.sel_rect = None;
        self.selection = None;
        self.selection_rows.clear();
        self.selection_space = SelectionSpace::Screen;
        self.dragging_sessions = false;
        self.dragging_tree = false;
        self.dragging_term = false;
        self.chat.forget_shown_approvals();
        self.attentions().for_each(|card| card.shown = false);
    }

    fn modal_open(&self) -> bool {
        self.launch_open
            || self.resume_open
            || self.settings_open
            || self.permissions_open
            || self.models_open
            || self.advisor_open
            || self.memory_open
            || self.rewind.is_some()
            || self.connect.is_some()
            || self.devices.is_some()
            || self.logout.is_some()
            || self.inspect.is_some()
            || self.providers_open
    }

    fn draw(&mut self, frame: &mut ratatui::Frame) {
        let full = frame.area();
        if full.width < 40 || full.height < 8 {
            self.clear_frame_geometry();
            frame.render_widget(
                Paragraph::new("window too small")
                    .style(Style::default().fg(theme::YELLOW).bg(theme::BG_DARK)),
                full,
            );
            return;
        }

        // root: title / body / optional update notice / status.
        let root = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(u16::from(self.installed_update_notice.is_some())),
                Constraint::Length(1),
            ])
            .split(full);
        let (title_row, body, update_row, status_row) = (root[0], root[1], root[2], root[3]);

        // body: [sessions][splitter][center][splitter][tree] — CTRL's columns.
        // Rails collapse to 0 when toggled off from the title bar.
        let sess_w = if self.show_sessions {
            self.sessions_w
        } else {
            0
        };
        let tree_w = if self.show_tree { self.tree_w } else { 0 };
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(sess_w),
                Constraint::Length(if sess_w > 0 { 1 } else { 0 }),
                Constraint::Min(MIN_WORKSPACE_W),
                Constraint::Length(if tree_w > 0 { 1 } else { 0 }),
                Constraint::Length(tree_w),
            ])
            .split(body);
        let (r_sessions, r_split_a, center, r_split_b, r_file_rail) =
            (cols[0], cols[1], cols[2], cols[3], cols[4]);
        let (r_tree, r_split_tray, r_tray) = file_rail_rects(
            r_file_rail,
            self.tray.is_visible(),
            self.tray.desired_height(),
        );

        // center: breadcrumb / main surface / docked terminal (CTRL's rows).
        let term_visible = self.pty.is_active() && self.show_term;
        // Clamp the (resizable) dock height to the space available this frame so
        // the main surface always keeps at least MIN_CENTER_H rows.
        self.term_h = self.term_h.clamp(MIN_TERM_H, max_term_h(center.height));
        let (r_crumb, r_center, r_split_term, r_term) = if term_visible {
            let rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(1),
                    Constraint::Min(MIN_CENTER_H),
                    Constraint::Length(1),
                    Constraint::Length(self.term_h),
                ])
                .split(center);
            (rows[0], rows[1], rows[2], rows[3])
        } else {
            let rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(5)])
                .split(center);
            (rows[0], rows[1], Rect::default(), Rect::default())
        };
        self.r_body = body;
        self.r_sessions = r_sessions;
        self.r_tree = r_tree;
        self.r_tray = r_tray;
        self.r_center = r_center;
        self.r_term = r_term;
        self.r_center_col = center;
        self.r_split_sessions = r_split_a;
        self.r_split_tree = r_split_b;
        self.r_split_term = r_split_term;
        self.r_split_tray = r_split_tray;

        // deep chrome first
        frame.render_widget(Block::default().style(Style::default().bg(theme::BG)), full);

        // breadcrumb: ONLY detail beyond the title — the editor's full path or
        // the bound chat session id. Otherwise the reserved row stays blank.
        let crumb = match self.center {
            Center::Chat => self
                .session_id
                .map(|id| format!(" {:.8}", id.0.to_string()))
                .unwrap_or_default(),
            Center::Editor => format!(" {}", self.editor.crumb()),
            Center::Graph => String::new(),
            Center::WorkflowGraph => " workflow execution graph".into(),
            Center::Board => String::new(),
        };
        frame.render_widget(
            Paragraph::new(Span::styled(crumb, Style::default().fg(theme::COMMENT)))
                .style(Style::default().bg(theme::BG)),
            r_crumb,
        );

        // panels — visible unless toggled off from the title bar.
        if sess_w > 0 {
            self.rail.draw(frame, r_sessions);
            splitter(frame, r_split_a, true);
        }
        match self.center {
            Center::Chat => self.chat.draw(frame, r_center),
            Center::Editor => self.editor.draw(frame, r_center),
            Center::Graph => self.graph.draw(frame, r_center),
            Center::WorkflowGraph => self.workflow_graph.draw(frame, r_center),
            Center::Board => self.board.draw(frame, r_center),
        }
        if self.center != Center::Chat || self.modal_open() || self.image_view.is_some() {
            self.chat.forget_shown_approvals();
        }
        if tree_w > 0 {
            match self.right_rail_mode {
                RightRailMode::Files => self.tree.draw(frame, r_tree),
                RightRailMode::Usage => self.usage.draw(frame, r_tree),
                RightRailMode::Flow => self.flow.draw(frame, r_tree),
            }
            if r_tray.height > 0 {
                splitter(frame, r_split_tray, false);
                self.tray.draw(frame, r_tray);
            }
            splitter(frame, r_split_b, true);
        }
        if term_visible {
            self.pty.draw(frame, r_term);
            splitter(frame, r_split_term, false);
        }

        self.draw_title(frame, title_row);
        if let Some(notice) = &self.installed_update_notice {
            frame.render_widget(
                Paragraph::new(notice.as_str()).style(Style::default().fg(theme::COMMENT)),
                update_row,
            );
        }
        self.draw_status(frame, status_row);

        // Mouse-selection overlay: reverse-video the swept cells and snapshot
        // the frame's cell text. Chat/editor rows are additionally retained under
        // stable content-row ids so scrolling does not discard prior text.
        if let Some((a, b)) = self.selection {
            if let Some(rect) = self.sel_rect {
                let (stable_left, stable_right) = self.selection_columns(rect);
                let buf = frame.buffer_mut();
                let area = buf.area;
                self.frame_cells = (area.top()..area.bottom())
                    .map(|y| {
                        (area.left()..area.right())
                            .map(|x| {
                                buf.cell((x, y))
                                    .map(|c| c.symbol().to_string())
                                    .unwrap_or_default()
                            })
                            .collect()
                    })
                    .collect();
                if self.selection_space != SelectionSpace::Screen {
                    for screen_y in rect.y..rect.bottom() {
                        let stable_y = match self.selection_space {
                            SelectionSpace::Chat => self.chat.transcript_row_for_screen(screen_y),
                            SelectionSpace::Editor => {
                                self.editor.selection_row_for_screen(screen_y)
                            }
                            SelectionSpace::Screen => None,
                        };
                        if let Some(stable_y) = stable_y {
                            if let Some(row) = self.frame_cells.get(screen_y as usize) {
                                self.selection_rows.insert(stable_y, row.clone());
                            }
                            if stable_y >= a.1.min(b.1) && stable_y <= a.1.max(b.1) {
                                let (start, end) = if (a.1, a.0) <= (b.1, b.0) {
                                    (a, b)
                                } else {
                                    (b, a)
                                };
                                let x0 = if stable_y == start.1 {
                                    start.0.max(stable_left)
                                } else {
                                    stable_left
                                };
                                let x1 = if stable_y == end.1 {
                                    end.0.min(stable_right)
                                } else {
                                    stable_right
                                };
                                for x in x0..=x1 {
                                    if let Some(cell) = buf.cell_mut((x, screen_y)) {
                                        cell.set_style(
                                            cell.style().add_modifier(Modifier::REVERSED),
                                        );
                                    }
                                }
                            }
                        }
                    }
                } else if let Some(sp) = bounded_span((a.0, a.1 as u16), (b.0, b.1 as u16), rect) {
                    for y in sp.y0..=sp.y1 {
                        let x0 = if y == sp.y0 { sp.first_x0 } else { sp.left };
                        let x1 = if y == sp.y1 { sp.last_x1 } else { sp.right };
                        for x in x0..=x1 {
                            if let Some(cell) = buf.cell_mut((x, y)) {
                                cell.set_style(cell.style().add_modifier(Modifier::REVERSED));
                            }
                        }
                    }
                }
            }
        }

        // `/settings` + `/models` modal overlays — drawn last so they float
        // over everything.
        // Startup + session-resume overlays float over the clean workbench.
        if self.launch_open {
            self.draw_launch(frame);
        }
        if self.resume_open {
            self.draw_resume(frame);
        }
        if self.settings_open {
            self.draw_settings(frame);
        }
        if self.permissions_open {
            self.draw_permissions(frame);
        }
        if self.models_open {
            self.draw_models(frame);
        }
        if self.advisor_open {
            self.draw_advisor(frame);
        }
        if self.memory_open {
            self.draw_memory(frame);
        }
        if let Some(view) = &mut self.rewind {
            view.draw(frame);
        }
        if let Some(view) = &mut self.connect {
            view.draw(frame);
        }
        if let Some(view) = &mut self.devices {
            view.draw(frame);
        }
        if let Some(view) = &mut self.logout {
            view.draw(frame);
        }
        if let Some(panel) = &mut self.inspect {
            panel.draw(frame);
        }
        if self.providers_open {
            self.draw_providers(frame);
        }
        // The image viewer is a full-screen takeover — drawn last so its frame
        // covers everything; the pixels land after this paint (see `run`).
        if self.image_view.is_some() {
            self.draw_image_viewer(frame);
        }
    }

    /// Title row: project identity — workspace basename › current surface.
    /// Controls live on the BOTTOM row (buttons render in `draw_status`),
    /// keeping the mouse near the prompt box.
    fn draw_title(&self, frame: &mut ratatui::Frame, area: Rect) {
        frame.render_widget(
            Block::default().style(Style::default().bg(theme::BG_DARK)),
            area,
        );
        let name = std::path::Path::new(&self.workspace_root)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "ocean".into());
        let surface = match self.center {
            Center::Chat => "chat",
            Center::Editor => "editor",
            Center::Graph => "graph",
            Center::WorkflowGraph => "workflow graph",
            Center::Board => "board",
        };
        let line = Line::from(vec![
            Span::styled(
                format!("  {name}"),
                Style::default()
                    .fg(theme::FG)
                    .bg(theme::BG_DARK)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {} ", g("›", ">")),
                Style::default().fg(theme::EDGE).bg(theme::BG_DARK),
            ),
            Span::styled(
                surface,
                Style::default().fg(theme::COMMENT).bg(theme::BG_DARK),
            ),
        ]);
        frame.render_widget(Paragraph::new(line), area);
    }

    /// Bottom row — the control + info bar (mouse-first: closest to the
    /// prompt). Left: the six nav buttons, lit while active. Right of them:
    /// model · branch · health/error · activity · tok/s, built pure and
    /// width-aware in `status::segments` (survival ranks live there). The
    /// buttons fill `self.buttons` for click routing; geometry uses DISPLAY
    /// width, never scalar counts, so hit rects match painted glyphs.
    fn draw_status(&mut self, frame: &mut ratatui::Frame, area: Rect) {
        use unicode_width::UnicodeWidthStr as UW;
        frame.render_widget(
            Block::default().style(Style::default().bg(theme::BG_DARK)),
            area,
        );
        self.buttons.clear();
        let items: Vec<(&str, Btn, bool, ratatui::style::Color)> = vec![
            (
                g("≡", "[S]"),
                Btn::Sessions,
                self.show_sessions,
                theme::BLUE,
            ),
            (
                g("◒", "[C]"),
                Btn::Chat,
                self.center == Center::Chat,
                theme::CYAN,
            ),
            (
                g("✎", "[F]"),
                Btn::Editor,
                self.center == Center::Editor,
                theme::YELLOW,
            ),
            (
                g("⟠", "[G]"),
                Btn::Graph,
                matches!(self.center, Center::Graph | Center::WorkflowGraph),
                theme::MAGENTA,
            ),
            (
                g("⊟", "[T]"),
                Btn::Term,
                self.pty.is_active() && self.show_term,
                theme::GREEN,
            ),
            (g("◨", "[E]"), Btn::Tree, self.show_tree, theme::CYAN),
        ];
        let right = area.x + area.width;
        let mut x = area.x + 1;
        for (icon, btn, on, color) in items {
            let w = (UW::width(icon).max(1)) as u16;
            if x + w > right {
                break; // pathological width: never paint past the row
            }
            let fg = if on { color } else { theme::COMMENT };
            frame.render_widget(
                Paragraph::new(Span::styled(
                    icon.to_string(),
                    Style::default().fg(fg).bg(theme::BG_DARK),
                )),
                Rect::new(x, area.y, w, 1),
            );
            // Generous hit target: icon + trailing gap.
            self.buttons.push((Rect::new(x, area.y, w + 2, 1), btn));
            x += w + 2;
        }
        let strip_w = (x + 1).saturating_sub(area.x); // gap before the info run

        let data = self.status_data();
        let tone_color = |t: Tone| match t {
            Tone::Primary => theme::FG,
            Tone::Muted => theme::COMMENT,
            Tone::Warn => theme::YELLOW,
        };
        let seg_budget = area.width.saturating_sub(strip_w) as usize;
        let mut spans: Vec<Span> = Vec::new();
        let segs = status::segments(&data, seg_budget);
        for (i, seg) in segs.into_iter().enumerate() {
            spans.push(Span::styled(
                if i == 0 { " " } else { "  " },
                Style::default().fg(theme::EDGE),
            ));
            spans.push(Span::styled(
                seg.text,
                Style::default().fg(tone_color(seg.tone)),
            ));
        }
        if area.width > strip_w {
            frame.render_widget(
                Paragraph::new(Line::from(spans)).style(Style::default().bg(theme::BG_DARK)),
                Rect::new(area.x + strip_w, area.y, area.width - strip_w, 1),
            );
        }
    }
}

/// Start index for a selection-relative list window. The selected row remains
/// visible even when the modal is shorter than the full list.
fn selection_window_start(selected: usize, len: usize, visible: usize) -> usize {
    if visible == 0 || len <= visible {
        return 0;
    }
    selected
        .min(len - 1)
        .saturating_add(1)
        .saturating_sub(visible)
        .min(len - visible)
}

/// Sanitize one terminal row and clamp it by display cells, reserving an
/// ellipsis where it fits. Paths and transcript-derived titles are untrusted
/// terminal text even when they originated on the local filesystem.
fn truncate_cells(raw: &str, max_width: usize) -> String {
    let clean = sanitize_line(raw);
    if UnicodeWidthStr::width(clean.as_str()) <= max_width {
        return clean;
    }
    if max_width == 0 {
        return String::new();
    }

    let ellipsis = g("…", "...");
    let ellipsis_width = UnicodeWidthStr::width(ellipsis);
    let (limit, suffix) = if ellipsis_width <= max_width {
        (max_width - ellipsis_width, ellipsis)
    } else {
        (max_width, "")
    };
    let mut out = String::new();
    let mut width = 0usize;
    for ch in clean.chars() {
        let ch_width = ch.width().unwrap_or(0);
        if width + ch_width > limit {
            break;
        }
        out.push(ch);
        width += ch_width;
    }
    out.push_str(suffix);
    out
}

fn quits(key: &crossterm::event::KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('q')
}

/// Whether this key on the start card is the beginning of a message. A space is not: it
/// opens the chosen line.
fn starts_a_message(key: &crossterm::event::KeyEvent) -> bool {
    let shortcut = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER;
    matches!(key.code, KeyCode::Char(c) if c != ' ') && !key.modifiers.intersects(shortcut)
}

/// Does `pos` (col, row) fall inside `r`?
fn rect_has(r: Rect, pos: (u16, u16)) -> bool {
    let (x, y) = pos;
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

/// A 1-cell splitter line between panels, CTRL-style.
fn splitter(frame: &mut ratatui::Frame, area: Rect, vertical: bool) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let ch = if vertical { "▏" } else { "─" };
    if vertical {
        for k in 0..area.height {
            frame.render_widget(
                Paragraph::new(Span::styled(ch, Style::default().fg(theme::EDGE)))
                    .style(Style::default().bg(theme::BG)),
                Rect::new(area.x, area.y + k, 1, 1),
            );
        }
    } else {
        frame.render_widget(
            Paragraph::new(Span::styled(
                ch.repeat(area.width as usize),
                Style::default().fg(theme::EDGE),
            ))
            .style(Style::default().bg(theme::BG)),
            area,
        );
    }
}

/// Short kind badge for the memory browser (`fact`→`fact`, keeps it compact).
fn short_kind(kind: &str) -> &str {
    match kind {
        "preference" => "pref",
        "relationship" => "rel",
        other => other,
    }
}

/// Truncate `s` to `max` display chars with an ellipsis (whitespace preserved).
fn truncate_str(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else if max == 0 {
        String::new()
    } else {
        format!(
            "{}…",
            s.chars().take(max.saturating_sub(1)).collect::<String>()
        )
    }
}

struct ModelPullForm {
    name: String,
    machines: Vec<String>,
    machine: usize,
    context: String,
    field: usize,
    error: Option<&'static str>,
}

impl ModelPullForm {
    fn new(mut peers: Vec<String>) -> Self {
        peers.push("local".into());
        Self {
            name: String::new(),
            machines: peers,
            machine: 0,
            context: "max".into(),
            field: 0,
            error: None,
        }
    }

    fn edit(&mut self, key: crossterm::event::KeyEvent) {
        self.error = None;
        match key.code {
            KeyCode::Tab | KeyCode::Down => self.field = (self.field + 1) % 3,
            KeyCode::BackTab | KeyCode::Up => self.field = (self.field + 2) % 3,
            KeyCode::Left if self.field == 1 => {
                self.machine = (self.machine + self.machines.len() - 1) % self.machines.len();
            }
            KeyCode::Right if self.field == 1 => {
                self.machine = (self.machine + 1) % self.machines.len();
            }
            _ => {
                let Some(text) = self.text_field() else {
                    return;
                };
                match key.code {
                    KeyCode::Char(ch)
                        if !ch.is_control()
                            && !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        text.push(ch);
                    }
                    KeyCode::Backspace => {
                        text.pop();
                    }
                    _ => {}
                }
            }
        }
    }

    fn text_field(&mut self) -> Option<&mut String> {
        match self.field {
            0 => Some(&mut self.name),
            2 => Some(&mut self.context),
            _ => None,
        }
    }

    fn request(&self) -> Result<(String, serde_json::Value), &'static str> {
        let name = self.name.trim();
        if name.is_empty() || name.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
            return Err("Enter an Ollama tag or an hf.co model name.");
        }
        let context = self.context.trim().to_ascii_lowercase();
        let context = if context == "max" {
            serde_json::json!("max")
        } else {
            let (digits, scale) = if let Some(digits) = context.strip_suffix('k') {
                (digits, 1024)
            } else if let Some(digits) = context.strip_suffix('m') {
                (digits, 1024 * 1024)
            } else {
                (context.as_str(), 1)
            };
            let tokens = digits
                .parse::<u32>()
                .ok()
                .and_then(|count| count.checked_mul(scale))
                .filter(|count| *count > 0)
                .ok_or("Enter max or a token count such as 256K.")?;
            serde_json::json!(tokens)
        };
        Ok((name.into(), context))
    }

    fn draw(&self, frame: &mut ratatui::Frame, inner: Rect) {
        let machine = &self.machines[self.machine];
        let fields = [
            ("Model", self.name.as_str()),
            (
                "Machine",
                if machine == "local" {
                    "this machine"
                } else {
                    machine
                },
            ),
            ("Context", self.context.as_str()),
        ];
        for (idx, (label, value)) in fields.into_iter().enumerate() {
            let selected = idx == self.field;
            let marker = if selected { g("▎", "|") } else { " " };
            let value = if idx == 1 && selected && self.machines.len() > 1 {
                format!("‹ {value} ›")
            } else {
                value.to_owned()
            };
            frame.render_widget(
                Paragraph::new(format!("{marker} {label:<8} {value}")).style(
                    Style::default().fg(theme::FG).bg(if selected {
                        theme::BG_HL
                    } else {
                        theme::SLATE
                    }),
                ),
                Rect::new(inner.x, inner.y + idx as u16, inner.width, 1),
            );
        }
        if inner.height > 3 {
            frame.render_widget(
                Paragraph::new(self.error.unwrap_or("Enter to download · Esc to cancel"))
                    .wrap(ratatui::widgets::Wrap { trim: true })
                    .style(Style::default().fg(theme::CYAN).bg(theme::SLATE)),
                Rect::new(inner.x, inner.y + 3, inner.width, inner.height - 3),
            );
        }
    }
}

async fn poll_model_pull(
    client: &DaemonClient,
    tx: &tokio::sync::mpsc::UnboundedSender<Action>,
    job: uuid::Uuid,
    name: &str,
) -> (Option<String>, Option<crate::shell::client::ModelsResponse>) {
    let name = truncate_str(name, 32);
    let interval = Duration::from_secs(2);
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let notice = loop {
        ticks.tick().await;
        let status = match client.model_pull_status(job).await {
            Ok(status) => status,
            Err(error) => return (Some(error), None),
        };
        let text = match status {
            ModelPullStatus::Pulling {
                waits_behind: Some(first),
                ..
            } => format!("↓ {name}  waits for {}", truncate_str(&first, 32)),
            ModelPullStatus::Pulling {
                completed_bytes,
                total_bytes,
                ..
            } => {
                if total_bytes == 0 {
                    format!("↓ {name}  downloading…")
                } else {
                    format!(
                        "↓ {name}  {:.1} / {:.1} GB",
                        completed_bytes as f64 / 1e9,
                        total_bytes as f64 / 1e9
                    )
                }
            }
            ModelPullStatus::Creating {
                context_tokens: Some(tokens),
            } => {
                format!(
                    "making {} copy…",
                    compact_tokens(u64::from(tokens), TokenUnits::Binary)
                )
            }
            ModelPullStatus::Creating {
                context_tokens: None,
            } => "making long-context copy…".into(),
            ModelPullStatus::Done {
                tools: Some(false), ..
            } => {
                break Some("This model can't call tools, so Ocean won't list it.");
            }
            ModelPullStatus::Done {
                warning: Some(_), ..
            } => {
                break Some(
                    "Ollama did not report a trained context. No long-context copy was made.",
                );
            }
            ModelPullStatus::Done { .. } => break None,
            ModelPullStatus::Failed {
                error: Some(error), ..
            } if error == "cancelled" => break Some("The download was cancelled."),
            ModelPullStatus::Failed {
                context_tokens: Some(_),
                ..
            } => {
                break Some("Ollama could not make the long-context copy.");
            }
            ModelPullStatus::Failed {
                context_tokens: None,
                ..
            } => {
                break Some("Ollama could not finish downloading this model.");
            }
        };
        if tx.send(Action::ModelPullProgress(job, text)).is_err() {
            return (None, None);
        }
    };
    match client.models().await {
        Ok(catalog) => (notice.map(str::to_owned), Some(catalog)),
        Err(_) => (
            Some(
                notice
                    .unwrap_or("Could not refresh the model list. Press r to retry.")
                    .into(),
            ),
            None,
        ),
    }
}

fn model_preload_route(entry: &ModelEntry) -> String {
    if entry.id.starts_with(&format!("{}/", entry.provider)) {
        entry.id.clone()
    } else {
        format!("{}/{}", entry.provider, entry.id)
    }
}

fn model_preload_name(entry: &ModelEntry) -> &str {
    let id = entry
        .id
        .split_once('/')
        .filter(|(provider, _)| *provider == entry.provider)
        .map_or(entry.id.as_str(), |(_, id)| id);
    if entry.provider == "mesh" {
        id.rsplit_once('@').map_or(id, |(name, _)| name)
    } else {
        id
    }
}

fn local_model_status(local: &LocalState) -> Vec<Span<'static>> {
    let dim = Style::default().fg(theme::COMMENT);
    let mut spans = Vec::new();
    match local.loaded {
        Some(true) => {
            spans.push(Span::styled("  ●", Style::default().fg(theme::GREEN)));
            spans.push(Span::styled(" loaded", dim));
        }
        Some(false) => {
            spans.push(Span::styled("  ○ not loaded", dim));
            if let Some(bytes) = local.size_bytes {
                spans.push(Span::styled(
                    format!(" · {:.0} GB", bytes as f64 / 1e9),
                    dim,
                ));
            }
        }
        None => {}
    }
    if let Some(tokens) = local.context_window {
        let separator = if spans.is_empty() { "  " } else { " · " };
        let context = compact_tokens(u64::from(tokens), TokenUnits::Binary);
        spans.push(Span::styled(format!("{separator}{context}"), dim));
    }
    spans
}

/// The footer line about the highlighted model: its context window, which the row
/// of a local one states already, and the price. A plan does not bill by token, but
/// there too the API's price tells what a model takes out of it.
fn model_facts(entry: &ModelEntry) -> String {
    let context = entry.facts.as_ref().map(|facts| {
        let window = compact_tokens(facts.context_window, TokenUnits::Decimal);
        format!("{window} context")
    });
    let hosted = entry.facts.as_ref().and_then(|facts| facts.price.as_ref());
    let listed = entry.local.as_ref().and_then(|local| local.price.as_ref());
    let price = hosted.or(listed).map(|price| {
        format!(
            "API price ${:.2} in, ${:.2} out per 1M tokens",
            price.input, price.output
        )
    });
    let facts: Vec<_> = context.into_iter().chain(price).collect();
    if facts.is_empty() {
        return String::new();
    }
    format!(" {}\n", facts.join(" · "))
}

fn local_model_rank(entry: &ModelEntry) -> u8 {
    match &entry.local {
        Some(local)
            if local
                .context_window
                .is_some_and(|tokens| tokens < 32 * 1024) =>
        {
            2
        }
        Some(local) if local.loaded == Some(true) => 0,
        _ => 1,
    }
}

/// Keep ready models first and preserve the catalog's group order.
/// Sort each Local group by serving state and label.
fn order_models(entries: Vec<ModelEntry>) -> Vec<ModelEntry> {
    let (ready, rest): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| e.ready);
    let mut ordered: Vec<_> = ready.into_iter().chain(rest).collect();
    for group in ordered.chunk_by_mut(|a, b| a.group == b.group && a.ready == b.ready) {
        if group[0].group == "Local" {
            group.sort_by_cached_key(|entry| (local_model_rank(entry), entry.label.to_lowercase()));
        }
    }
    ordered
}

/// Footer label for the per-turn thinking level (`None` = daemon default).
fn thinking_label(t: Option<ThinkingLevel>) -> &'static str {
    t.map_or("default", ThinkingLevel::as_str)
}

/// Cycle the thinking level through the effort levels the daemon's catalog
/// offers for the model being picked (issue #8): `default` plus exactly the
/// entry's `effort_levels`, in catalog order, wrapping both directions.
/// `default` (None) always stays available and stays distinct from `off` —
/// it sends nothing, so the daemon's global setting remains in force. An
/// empty (or unloaded) catalog list leaves `default` as the only choice: the
/// route's encoder sends no effort parameter, so offering one would lie.
fn cycle_thinking(
    cur: Option<ThinkingLevel>,
    dir: i8,
    allowed: &[String],
) -> Option<ThinkingLevel> {
    let order: Vec<Option<ThinkingLevel>> = std::iter::once(None)
        .chain(
            allowed
                .iter()
                .filter_map(|name| ThinkingLevel::from_name(name))
                .map(Some),
        )
        .collect();
    let i = order.iter().position(|o| *o == cur).unwrap_or(0) as i8;
    let n = order.len() as i8;
    order[(((i + dir) % n + n) % n) as usize]
}

/// Order two selection endpoints into (start, end) reading order — by row,
/// then column — so a drag upward/leftward selects the same span as one
/// downward/rightward.
fn order_cells(a: (u16, u16), b: (u16, u16)) -> ((u16, u16), (u16, u16)) {
    if (a.1, a.0) <= (b.1, b.0) {
        (a, b)
    } else {
        (b, a)
    }
}

/// Inclusive row/column span of a pane-bound selection. The ordered endpoints
/// are clamped into `rect`'s row range, and every row's columns are restricted
/// to `rect`. The first row's start column comes from the (rect-clamped) anchor
/// only when the anchor row is inside the rect; otherwise that boundary row
/// reads as a full-width continuation (anchor sat above the pane). Symmetric
/// for the head/last row. Shared by the overlay painter and `selection_text`
/// so the highlighted region and the copied text always agree.
struct SelSpan {
    /// First included row (inclusive).
    y0: u16,
    /// Last included row (inclusive).
    y1: u16,
    /// Start column on the first included row.
    first_x0: u16,
    /// End column on the last included row.
    last_x1: u16,
    /// Rect left column (start of middle/last rows).
    left: u16,
    /// Rect right column, inclusive (end of first/middle rows).
    right: u16,
}

/// Derive the bounded span of a selection inside `rect`. Returns `None` for a
/// zero-area rect or when the ordered endpoints don't overlap it vertically.
fn bounded_span(a: (u16, u16), b: (u16, u16), rect: Rect) -> Option<SelSpan> {
    if rect.width == 0 || rect.height == 0 {
        return None;
    }
    let (s, e) = order_cells(a, b);
    let top = rect.y;
    let bottom = rect.bottom().saturating_sub(1);
    let left = rect.x;
    let right = rect.right().saturating_sub(1);
    let y0 = s.1.clamp(top, bottom);
    let y1 = e.1.clamp(top, bottom);
    if y0 > y1 {
        return None;
    }
    let anchor_in = (s.1 >= top) && (s.1 <= bottom);
    let head_in = (e.1 >= top) && (e.1 <= bottom);
    let first_x0 = if anchor_in { s.0.max(left) } else { left };
    let last_x1 = if head_in { e.0.min(right) } else { right };
    Some(SelSpan {
        y0,
        y1,
        first_x0,
        last_x1,
        left,
        right,
    })
}

/// Clamp a screen position into `rect`'s inclusive bounds — a drag head swept
/// past a pane border saturates at the lane edge.
fn clamp_pos(pos: (u16, u16), rect: Rect) -> (u16, u16) {
    let x = pos.0.clamp(rect.x, rect.right().saturating_sub(1));
    let y = pos.1.clamp(rect.y, rect.bottom().saturating_sub(1));
    (x, y)
}

/// Extract the text of a linear (terminal-style) selection from a frame's cell
/// snapshot, BOUND to `rect`: first row from the anchor column to the rect's
/// right edge, middle rows spanning the rect's full width, last row from the
/// rect's left edge to the head column. Cells outside the rect's columns are
/// never read, so a sweep inside one lane can't copy a sibling lane's text.
/// Rows are right-trimmed (panel padding isn't content); a selection of pure
/// padding yields the empty string so releasing on a blank area copies nothing.
fn selection_text(cells: &[Vec<String>], a: (u16, u16), b: (u16, u16), rect: Rect) -> String {
    let Some(sp) = bounded_span(a, b, rect) else {
        return String::new();
    };
    let mut out: Vec<String> = Vec::new();
    for y in sp.y0..=sp.y1 {
        let x0 = (if y == sp.y0 { sp.first_x0 } else { sp.left }) as usize;
        let x_end = (if y == sp.y1 { sp.last_x1 } else { sp.right }) as usize;
        let Some(row) = cells.get(y as usize) else {
            continue;
        };
        if row.is_empty() {
            out.push(String::new());
            continue;
        }
        let x1 = x_end.min(row.len().saturating_sub(1));
        if x0 > x1 || x0 >= row.len() {
            out.push(String::new());
            continue;
        }
        out.push(row[x0..=x1].concat().trim_end().to_string());
    }
    let text = out.join("\n");
    if text.trim().is_empty() {
        String::new()
    } else {
        text
    }
}

/// Stable-row equivalent of [`selection_text`] for a chat transcript selection
/// that crossed viewport scrolls. Rows are populated incrementally from frames
/// the operator actually saw; missing rows are skipped rather than fabricated.
fn stable_selection_text(
    rows: &BTreeMap<usize, Vec<String>>,
    a: (u16, usize),
    b: (u16, usize),
    left: u16,
    right: u16,
) -> String {
    let (s, e) = if (a.1, a.0) <= (b.1, b.0) {
        (a, b)
    } else {
        (b, a)
    };
    let mut out = Vec::new();
    for row_index in s.1..=e.1 {
        let Some(row) = rows.get(&row_index) else {
            continue;
        };
        let x0 = if row_index == s.1 {
            s.0.max(left)
        } else {
            left
        } as usize;
        let x_end = if row_index == e.1 {
            e.0.min(right)
        } else {
            right
        } as usize;
        if row.is_empty() || x0 >= row.len() || x0 > x_end {
            out.push(String::new());
            continue;
        }
        let x1 = x_end.min(row.len().saturating_sub(1));
        out.push(row[x0..=x1].concat().trim_end().to_string());
    }
    let text = out.join("\n");
    if text.trim().is_empty() {
        String::new()
    } else {
        text
    }
}

fn dictation_transcript_text(text: &str) -> String {
    // STT is provider-controlled text. Preserve whitespace controls only as
    // word boundaries and drop every other control byte before it can reach a
    // raw composer Span (ESC/BEL would desynchronize the terminal).
    let clean: String = text
        .chars()
        .filter_map(|ch| {
            if ch.is_control() {
                ch.is_whitespace().then_some(' ')
            } else {
                Some(ch)
            }
        })
        .collect();
    clean.split_whitespace().collect::<Vec<_>>().join(" ")
}

const MAX_CLIPBOARD_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const MAX_IMAGES_PER_PASTE: usize = 8;

fn image_mime(path: &std::path::Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// Parse a Finder/terminal file paste only when the complete nonblank payload is
/// a bounded list of existing supported image files. This all-or-nothing rule
/// prevents ordinary prose containing one path from disappearing into attachments.
fn pasted_image_paths(text: &str) -> Option<Vec<PathBuf>> {
    let paths: Vec<PathBuf> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let unquoted = line
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .or_else(|| line.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
                .unwrap_or(line);
            PathBuf::from(unquoted)
        })
        .collect();
    (!paths.is_empty() && paths.len() <= MAX_IMAGES_PER_PASTE)
        .then_some(paths)
        .filter(|paths| {
            paths
                .iter()
                .all(|path| path.is_file() && image_mime(path).is_some())
        })
}

fn read_image_paths(paths: &[PathBuf]) -> Result<Vec<ocean_agent_sdk::TurnImage>, String> {
    use base64::Engine;

    paths
        .iter()
        .map(|path| {
            let mime_type =
                image_mime(path).ok_or_else(|| format!("unsupported image: {}", path.display()))?;
            let metadata =
                std::fs::metadata(path).map_err(|e| format!("image {}: {e}", path.display()))?;
            if metadata.len() == 0 || metadata.len() > MAX_CLIPBOARD_IMAGE_BYTES as u64 {
                return Err(format!(
                    "image {} is empty or exceeds 20 MiB",
                    path.display()
                ));
            }
            let bytes =
                std::fs::read(path).map_err(|e| format!("image {}: {e}", path.display()))?;
            Ok(ocean_agent_sdk::TurnImage {
                mime_type: mime_type.into(),
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
            })
        })
        .collect()
}

/// Read an image from the macOS pasteboard without blocking the UI thread.
/// `osascript` supplies TIFF/PNG bytes; `sips` normalizes TIFF to PNG because all
/// Ocean vision providers and kitty's viewer understand PNG consistently.
fn read_clipboard_image() -> Result<ocean_agent_sdk::TurnImage, String> {
    use base64::Engine;
    use std::process::Command;

    let dir = std::env::temp_dir().join(format!("ocean-clipboard-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("clipboard image: {e}"))?;
    let tiff = dir.join("clipboard.tiff");
    let png = dir.join("clipboard.png");
    let script = format!(
        "set imageData to the clipboard as TIFF picture\nset outFile to open for access POSIX file {} with write permission\nset eof outFile to 0\nwrite imageData to outFile\nclose access outFile",
        applescript_string(&tiff.to_string_lossy())
    );
    let capture = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .map_err(|e| format!("clipboard image unavailable: {e}"))?;
    if !capture.status.success() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err("clipboard does not contain an image".into());
    }
    let convert = Command::new("sips")
        .args(["-s", "format", "png"])
        .arg(&tiff)
        .args(["--out"])
        .arg(&png)
        .output()
        .map_err(|e| format!("clipboard image conversion failed: {e}"))?;
    if !convert.status.success() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err("clipboard image conversion failed".into());
    }
    let bytes = std::fs::read(&png).map_err(|e| format!("clipboard image: {e}"))?;
    let _ = std::fs::remove_dir_all(&dir);
    if bytes.is_empty() || bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err("clipboard image is empty or exceeds 20 MiB".into());
    }
    Ok(ocean_agent_sdk::TurnImage {
        mime_type: "image/png".into(),
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

fn applescript_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Put `text` on the system clipboard via `pbcopy` (the workbench is macOS-first
/// today; Linux would add xclip/wl-copy here). Runs off the UI thread.
fn copy_to_clipboard(text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("pbcopy")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    child
        .stdin
        .take()
        .ok_or_else(|| "no stdin".to_string())?
        .write_all(text.as_bytes())
        .map_err(|e| e.to_string())?;
    child.wait().map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::error::TryRecvError;

    #[test]
    fn app_helpers_rect_has_includes_edges_but_not_adjacent_cells() {
        let rect = Rect::new(4, 7, 5, 4);
        for pos in [(6, 8), (4, 8), (8, 8), (6, 7), (6, 10)] {
            assert!(rect_has(rect, pos), "expected {pos:?} inside the pane");
        }
        for pos in [(3, 8), (9, 8), (6, 6), (6, 11)] {
            assert!(!rect_has(rect, pos), "expected {pos:?} outside the pane");
        }
    }

    #[test]
    fn turn_stop_note_names_only_early_stops() {
        assert_eq!(
            turn_stop_note(Some("repeat")),
            Some("stopped: kept repeating the same step")
        );
        assert_eq!(
            turn_stop_note(Some("max_turns")),
            Some("stopped: reached the step limit")
        );
        for reason in [None, Some("completed"), Some("cancelled")] {
            assert_eq!(turn_stop_note(reason), None, "{reason:?}");
        }
    }

    #[test]
    fn app_helpers_clamp_pos_uses_inclusive_pane_edges() {
        let rect = Rect::new(4, 7, 5, 4);
        assert_eq!(clamp_pos((6, 8), rect), (6, 8));
        assert_eq!(clamp_pos((3, 6), rect), (4, 7));
        assert_eq!(clamp_pos((9, 11), rect), (8, 10));
        assert_eq!(clamp_pos((u16::MAX, u16::MAX), rect), (8, 10));
    }

    #[test]
    fn app_helpers_bounded_span_rejects_zero_area() {
        assert!(bounded_span((4, 7), (6, 8), Rect::new(4, 7, 0, 4)).is_none());
        assert!(bounded_span((4, 7), (6, 8), Rect::new(4, 7, 5, 0)).is_none());
    }

    #[test]
    fn app_helpers_bounded_span_orders_reversed_endpoints() {
        let rect = Rect::new(4, 7, 5, 4);
        let span = bounded_span((5, 9), (7, 8), rect).expect("span across two rows");
        assert_eq!((span.y0, span.y1), (8, 9));
        assert_eq!((span.first_x0, span.last_x1), (7, 5));

        let span = bounded_span((7, 8), (5, 8), rect).expect("span within one row");
        assert_eq!((span.y0, span.y1), (8, 8));
        assert_eq!((span.first_x0, span.last_x1), (5, 7));
    }

    #[test]
    fn app_helpers_bounded_span_clamps_rows_with_full_width_continuations() {
        let rect = Rect::new(4, 7, 5, 4);
        for (anchor, head, rows, cols) in [
            ((6, 6), (7, 9), (7, 9), (4, 7)),
            ((5, 8), (6, 11), (8, 10), (5, 8)),
            ((6, 6), (6, 11), (7, 10), (4, 8)),
        ] {
            let span = bounded_span(anchor, head, rect).expect("span overlaps the pane");
            assert_eq!((span.y0, span.y1), rows);
            assert_eq!((span.first_x0, span.last_x1), cols);
            assert_eq!((span.left, span.right), (4, 8));
        }
    }

    #[test]
    fn app_helpers_max_term_h_floors_small_heights_and_reserves_center_space() {
        let reserved = MIN_CENTER_H + 2; // Breadcrumb and splitter each take one row.
        assert_eq!(max_term_h(0), MIN_TERM_H);
        assert_eq!(max_term_h(reserved + MIN_TERM_H - 1), MIN_TERM_H);
        assert_eq!(max_term_h(reserved + MIN_TERM_H), MIN_TERM_H);
        assert_eq!(max_term_h(reserved + MIN_TERM_H + 1), MIN_TERM_H + 1);
        assert_eq!(max_term_h(reserved + 30), 30);
    }

    fn helper_model_entry(provider: &str, id: &str) -> ModelEntry {
        ModelEntry {
            id: id.into(),
            provider: provider.into(),
            label: id.into(),
            ready: true,
            tier: None,
            group: String::new(),
            local: None,
            facts: None,
            effort_levels: Vec::new(),
        }
    }

    #[test]
    fn app_helpers_truncate_str_counts_characters() {
        assert_eq!(truncate_str("héllo", 6), "héllo");
        assert_eq!(truncate_str("héllo", 5), "héllo");
        assert_eq!(truncate_str("héllo", 0), "");
        assert_eq!(truncate_str("héllo", 1), "…");
        assert_eq!(truncate_str("héllo", 3), "hé…");
    }

    #[test]
    fn app_helpers_short_kind_abbreviates_only_known_kinds() {
        assert_eq!(short_kind("preference"), "pref");
        assert_eq!(short_kind("relationship"), "rel");
        assert_eq!(short_kind("fact"), "fact");
    }

    #[test]
    fn app_helpers_image_mime_recognizes_supported_extensions() {
        for (filename, expected) in [
            ("image.png", Some("image/png")),
            ("image.PNG", Some("image/png")),
            ("image.jpg", Some("image/jpeg")),
            ("image.jpeg", Some("image/jpeg")),
            ("image.gif", Some("image/gif")),
            ("image.webp", Some("image/webp")),
            ("image.txt", None),
            ("image", None),
        ] {
            assert_eq!(
                image_mime(std::path::Path::new(filename)),
                expected,
                "{filename}",
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn app_helpers_image_mime_rejects_non_utf8_extension() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        use std::path::Path;

        assert_eq!(
            image_mime(Path::new(OsStr::from_bytes(b"image.\xff"))),
            None
        );
    }

    #[test]
    fn app_helpers_local_model_rank_prioritizes_context_before_load_state() {
        let mut entry = helper_model_entry("ollama", "qwen");
        assert_eq!(local_model_rank(&entry), 1);

        for (loaded, context_window, expected) in [
            (Some(true), Some(32_767), 2),
            (Some(false), Some(32_767), 2),
            (Some(true), Some(32_768), 0),
            (Some(true), Some(65_536), 0),
            (Some(true), None, 0),
            (Some(false), Some(65_536), 1),
            (None, None, 1),
        ] {
            entry.local = Some(LocalState {
                loaded,
                context_window,
                size_bytes: None,
                expires_at: None,
                endpoint: None,
                price: None,
            });
            assert_eq!(
                local_model_rank(&entry),
                expected,
                "loaded={loaded:?}, context_window={context_window:?}",
            );
        }
    }

    #[test]
    fn app_helpers_model_preload_name_strips_matching_provider_and_mesh_host() {
        for (provider, id, expected) in [
            ("ollama", "ollama/qwen", "qwen"),
            ("ollama", "other/qwen", "other/qwen"),
            ("ollama", "qwen", "qwen"),
            ("ollama", "ollama/qwen@studio", "qwen@studio"),
            ("mesh", "mesh/qwen@studio", "qwen"),
            ("mesh", "mesh/qwen", "qwen"),
            ("mesh", "mesh/qwen@variant@studio", "qwen@variant"),
        ] {
            let entry = helper_model_entry(provider, id);
            assert_eq!(model_preload_name(&entry), expected, "{provider}: {id}");
        }
    }

    fn grid(rows: &[&str]) -> Vec<Vec<String>> {
        rows.iter()
            .map(|r| r.chars().map(|c| c.to_string()).collect())
            .collect()
    }

    fn key_with_modifiers(code: KeyCode, modifiers: KeyModifiers) -> crossterm::event::KeyEvent {
        crossterm::event::KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: crossterm::event::KeyEventState::NONE,
        }
    }

    #[test]
    fn option_space_is_the_dictation_toggle_without_claiming_plain_space() {
        assert!(App::is_dictation_toggle_key(&key_with_modifiers(
            KeyCode::Char(' '),
            KeyModifiers::ALT,
        )));
        assert!(App::is_dictation_toggle_key(&key_with_modifiers(
            KeyCode::Char('\u{a0}'),
            KeyModifiers::NONE,
        )));
        assert!(!App::is_dictation_toggle_key(&key_with_modifiers(
            KeyCode::Char(' '),
            KeyModifiers::NONE,
        )));
    }
    fn key_with_kind(code: KeyCode, kind: KeyEventKind) -> CrosstermEvent {
        CrosstermEvent::Key(crossterm::event::KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind,
            state: crossterm::event::KeyEventState::NONE,
        })
    }

    #[test]
    fn dictation_transcript_text_normalizes_controls_and_collapses_whitespace() {
        assert_eq!(
            dictation_transcript_text("  hello\nworld\tfrom\u{1b}[2JOcean\u{7}  "),
            "hello world from[2JOcean"
        );
        assert!(dictation_transcript_text(" \n\t\u{1b}\u{7} ").is_empty());
        assert!(dictation_transcript_text("safe\u{1b}[31mtext")
            .chars()
            .all(|ch| !ch.is_control()));
    }

    #[test]
    fn typing_during_transcription_lands_in_composer_and_esc_cancels_keeping_draft() {
        let mut app = offline_app();
        app.active_dictation_id = Some(4);
        app.chat.update(&Action::DictationStart {
            id: 4,
            toggle: true,
        });
        app.chat.update(&Action::DictationCaptureStarted { id: 4 });
        app.chat.update(&Action::DictationStop { id: 4 });

        assert!(app.chat.dictation_transcribing());
        assert!(!app.chat.dictation_blocks_input());
        assert!(!app.chat.dictation_is_active());

        for ch in ['h', 'i', ' '] {
            app.on_crossterm(key_with_kind(KeyCode::Char(ch), KeyEventKind::Press));
        }
        assert_eq!(app.chat.composer_text(), "hi ");
        assert!(app.chat.dictation_transcribing());

        app.on_crossterm(key_with_kind(KeyCode::Esc, KeyEventKind::Press));
        assert!(app.active_dictation_id.is_none());
        assert!(!app.chat.dictation_transcribing());
        assert_eq!(app.chat.composer_text(), "hi ");

        // A late transcript for the cancelled generation cannot mutate the draft.
        app.dispatch(Action::DictationTranscribed {
            id: 4,
            transcript: Ok("late words".into()),
        });
        assert_eq!(app.chat.composer_text(), "hi ");
    }

    #[test]
    fn dictation_transcript_lands_at_cursor_after_typing_during_transcription() {
        let mut app = offline_app();
        app.active_dictation_id = Some(5);
        app.chat.update(&Action::DictationStart {
            id: 5,
            toggle: true,
        });
        app.chat.update(&Action::DictationCaptureStarted { id: 5 });
        app.chat.update(&Action::DictationStop { id: 5 });

        for ch in ['a', '你', 'b'] {
            app.on_crossterm(key_with_kind(KeyCode::Char(ch), KeyEventKind::Press));
        }
        app.on_crossterm(key_with_kind(KeyCode::Left, KeyEventKind::Press));
        assert_eq!(app.chat.composer_text(), "a你b");

        app.dispatch(Action::DictationTranscribed {
            id: 5,
            transcript: Ok("  hello\tworld\u{7}  ".into()),
        });
        assert_eq!(app.chat.composer_text(), "a你 hello world b");
        assert!(app.active_dictation_id.is_none());
        assert!(!app.chat.dictation_transcribing());
        assert!(app.chat.can_start_dictation());

        // An empty/control-only transcript notifies and leaves the draft intact.
        app.active_dictation_id = Some(6);
        app.chat.update(&Action::DictationStart {
            id: 6,
            toggle: true,
        });
        app.chat.update(&Action::DictationStop { id: 6 });
        app.dispatch(Action::DictationTranscribed {
            id: 6,
            transcript: Ok(" \n\t\u{1b} ".into()),
        });
        assert_eq!(app.status, "didn't catch that");
        assert!(app.active_dictation_id.is_none());
        assert!(!app.chat.dictation_transcribing());
        assert_eq!(app.chat.composer_text(), "a你 hello world b");
    }

    #[test]
    fn voice_send_toggle_transcript_is_inserted_but_not_sent_by_default() {
        let mut app = offline_app();
        assert_eq!(app.voice_send, dictation::VoiceSend::Hold);
        app.active_dictation_id = Some(21);
        app.chat.update(&Action::DictationStart {
            id: 21,
            toggle: true,
        });
        app.chat.update(&Action::DictationStop { id: 21 });
        assert!(app.chat.dictation_is_toggle());
        app.dispatch(Action::DictationTranscribed {
            id: 21,
            transcript: Ok("toggle stays".into()),
        });
        assert_eq!(app.chat.composer_text(), "toggle stays");
        assert!(!app.chat.is_busy());
        assert!(!app.chat.dictation_is_toggle());
        assert!(app.active_dictation_id.is_none());
    }

    #[test]
    fn voice_send_never_keeps_a_hold_transcript_in_the_composer() {
        let mut app = offline_app();
        app.voice_send = dictation::VoiceSend::Never;
        app.active_dictation_id = Some(22);
        app.chat.update(&Action::DictationStart {
            id: 22,
            toggle: false,
        });
        app.chat.update(&Action::DictationStop { id: 22 });
        assert!(!app.chat.dictation_is_toggle());
        app.dispatch(Action::DictationTranscribed {
            id: 22,
            transcript: Ok("hold stays".into()),
        });
        assert_eq!(app.chat.composer_text(), "hold stays");
        assert!(!app.chat.is_busy());
    }

    #[tokio::test]
    async fn voice_send_hold_sends_a_hold_transcript_on_arrival() {
        let mut app = offline_app();
        assert_eq!(app.voice_send, dictation::VoiceSend::Hold);
        app.active_dictation_id = Some(23);
        app.chat.update(&Action::DictationStart {
            id: 23,
            toggle: false,
        });
        app.chat.update(&Action::DictationStop { id: 23 });
        app.dispatch(Action::DictationTranscribed {
            id: 23,
            transcript: Ok("send on arrival".into()),
        });
        assert_eq!(app.chat.composer_text(), "");
        assert!(app.chat.is_busy());
        assert!(app.active_dictation_id.is_none());
    }

    #[test]
    fn dictation_capture_error_is_surfaced_verbatim() {
        let mut app = offline_app();
        let message = "microphone permission denied (input device \"MacBook Pro Microphone\"): \
            unauthorized timeout; grant Microphone access to iTerm in System Settings → \
            Privacy & Security → Microphone"
            .to_string();
        assert!(message.chars().count() > 120);
        app.active_dictation_id = Some(7);
        app.dispatch(Action::DictationCaptured {
            id: 7,
            audio: Err(message.clone()),
        });
        assert_eq!(app.status, message);
        assert!(app.active_dictation_id.is_none());
    }

    #[test]
    fn enhanced_space_tap_inserts_one_space_without_opening_microphone() {
        let mut app = offline_app();
        app.set_hold_to_dictate(true);
        app.on_crossterm(key_with_kind(KeyCode::Char(' '), KeyEventKind::Press));
        assert!(app.space_hold.is_some());
        assert_eq!(app.chat.composer_text(), "");

        app.on_crossterm(key_with_kind(KeyCode::Char(' '), KeyEventKind::Release));
        assert!(app.space_hold.is_none());
        assert_eq!(app.chat.composer_text(), " ");
        assert!(app.active_dictation_id.is_none());
    }

    #[test]
    fn legacy_terminal_space_stays_immediate_text_input() {
        let mut app = offline_app();
        app.set_hold_to_dictate(false);
        app.on_crossterm(key_with_kind(KeyCode::Char(' '), KeyEventKind::Press));
        app.on_crossterm(key_with_kind(KeyCode::Char(' '), KeyEventKind::Release));
        assert_eq!(app.chat.composer_text(), " ");
        assert!(app.space_hold.is_none());
    }

    #[test]
    fn pasted_image_paths_accepts_multiple_existing_images_only() {
        let dir = std::env::temp_dir().join(format!("ocean-paste-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("first.jpg");
        let second = dir.join("second.png");
        std::fs::write(&first, b"jpeg fixture").unwrap();
        std::fs::write(&second, b"png fixture").unwrap();
        let paste = format!("{}\n{}", first.display(), second.display());
        assert_eq!(pasted_image_paths(&paste), Some(vec![first, second]));
        assert!(pasted_image_paths("this is ordinary text").is_none());
        assert!(pasted_image_paths("/missing/image.jpg").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn advisor_off_suppresses_late_in_flight_advisor_event() {
        let mut app = offline_app();
        app.advisor_ctl = Some(ocean_agent_sdk::AdvisorControl {
            enabled: false,
            model: None,
        });
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::Extension {
            extension: "advisor".into(),
            payload: serde_json::json!({
                "note": "stale advisor card must not paint",
                "severity": "warning",
                "model": "test-advisor"
            }),
            scope: None,
        })));
        let rendered = render_app_to_string(&mut app, 100, 28);
        assert!(!rendered.contains("stale advisor card must not paint"));
    }

    #[test]
    fn stable_chat_selection_keeps_rows_seen_before_and_after_scroll() {
        let mut rows = BTreeMap::new();
        rows.insert(8, grid(&["eight row"])[0].clone());
        rows.insert(9, grid(&["nine row"])[0].clone());
        rows.insert(10, grid(&["ten row"])[0].clone());
        assert_eq!(
            stable_selection_text(&rows, (2, 8), (5, 10), 0, 8),
            "ght row\nnine row\nten ro"
        );
        assert_eq!(
            stable_selection_text(&rows, (5, 10), (2, 8), 0, 8),
            "ght row\nnine row\nten ro",
            "reverse drag copies the same retained rows"
        );
    }

    #[test]
    fn editor_selection_retains_rows_across_scroll_and_reverses_cleanly() {
        let mut app = offline_app();
        let path = PathBuf::from(&app.workspace_root).join("selection.rs");
        let contents = (0..40)
            .map(|row| format!("row-{row:02} payload"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, contents).expect("write editor selection fixture");
        app.editor.open(path.clone());
        app.center = Center::Editor;
        app.focus_to(Focus::Center);
        app.on_crossterm(key_event(KeyCode::Enter)); // promote peek to editable source
        render_app_to_string(&mut app, 80, 20);

        let center = app.r_center;
        let (left, right) = app
            .editor
            .selection_columns()
            .expect("editor text viewport rendered");
        let top = center.y + 2;
        let bottom = center.bottom() - 2;
        app.on_crossterm(mouse(MouseEventKind::Down(MouseButton::Left), left, top));
        app.on_crossterm(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            right,
            bottom,
        ));
        render_app_to_string(&mut app, 80, 20);

        // Wheel while the button remains armed. Each painted viewport contributes
        // its stable document rows, so copy is not limited to the final frame.
        for _ in 0..4 {
            app.on_crossterm(mouse(MouseEventKind::ScrollDown, left, bottom));
            render_app_to_string(&mut app, 80, 20);
        }
        app.on_crossterm(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            left + 5,
            bottom,
        ));
        render_app_to_string(&mut app, 80, 20);

        let (anchor, head) = app.selection.expect("editor drag remains live");
        assert!(app.selection_space == SelectionSpace::Editor);
        assert!(head.1 > anchor.1, "scroll advances the stable document row");
        let copied = stable_selection_text(&app.selection_rows, anchor, head, left, right);
        let reversed = stable_selection_text(&app.selection_rows, head, anchor, left, right);
        assert_eq!(copied, reversed, "reverse drag copies the same editor span");
        let lines: Vec<_> = copied.lines().collect();
        assert_eq!(lines.first(), Some(&"row-00 payload"));
        let expected_last = format!("row-{:02}", head.1);
        assert_eq!(lines.last(), Some(&expected_last.as_str()));
        assert_eq!(lines.len(), head.1 - anchor.1 + 1);
        assert!(
            lines.iter().all(|line| !line.starts_with(' ')),
            "painted line-number gutter is excluded from editor copy"
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn selection_orders_endpoints_both_drag_directions() {
        // Dragging up-left must select the same span as down-right.
        assert_eq!(order_cells((5, 2), (1, 0)), ((1, 0), (5, 2)));
        assert_eq!(order_cells((1, 0), (5, 2)), ((1, 0), (5, 2)));
        // Same row: earlier column first.
        assert_eq!(order_cells((7, 3), (2, 3)), ((2, 3), (7, 3)));
    }

    #[test]
    fn selection_text_is_linear_like_a_terminal() {
        let cells = grid(&["hello world", "second line", "tail row   "]);
        // Full-frame rect keeps the legacy terminal-style semantics: mid-first
        // row through mid-last row, first row from anchor, middle whole, last
        // row up to the head. Trailing padding trimmed.
        let full = Rect::new(0, 0, 11, 3);
        let text = selection_text(&cells, (6, 0), (3, 2), full);
        assert_eq!(text, "world\nsecond line\ntail");
        // Same-row span.
        assert_eq!(selection_text(&cells, (0, 1), (5, 1), full), "second");
        // Reverse drag selects the same text.
        assert_eq!(
            selection_text(&cells, (3, 2), (6, 0), full),
            selection_text(&cells, (6, 0), (3, 2), full),
        );
    }

    #[test]
    fn selection_of_pure_padding_copies_nothing() {
        let cells = grid(&["          ", "          "]);
        let full = Rect::new(0, 0, 10, 2);
        assert_eq!(selection_text(&cells, (1, 0), (8, 1), full), "");
    }

    #[test]
    fn selection_text_never_crosses_into_a_sibling_lane() {
        // Left rail sentinel "L", pane content, right rail sentinel "R". With
        // the OLD whole-width selection_text the middle row would copy the full
        // frame ("LLLworldRRR"); the pane-bounded rect must yield only the
        // middle band across all three rows.
        let cells = grid(&["LLLhelloRRR", "LLLworldRRR", "LLLthereRRR"]);
        // Pane occupies columns 3..=7 (x=3, width=5), all three rows.
        let pane = Rect::new(3, 0, 5, 3);
        assert_eq!(
            selection_text(&cells, (3, 0), (7, 2), pane),
            "hello\nworld\nthere",
        );
        // Reverse drag over the same grid selects identical text.
        assert_eq!(
            selection_text(&cells, (7, 2), (3, 0), pane),
            selection_text(&cells, (3, 0), (7, 2), pane),
        );
    }

    #[test]
    fn selection_text_clamps_a_head_dragged_past_the_pane_edge() {
        let cells = grid(&["LLLhelloRRR", "LLLworldRRR", "LLLthereRRR"]);
        let pane = Rect::new(3, 0, 5, 3);
        // Head far past the pane's bottom-right corner saturates at the edges.
        assert_eq!(
            selection_text(&cells, (4, 0), (50, 50), pane),
            "ello\nworld\nthere",
        );
        // An endpoint dragged to a column left of the pane saturates at the
        // left edge — the rail sentinel at column 0 never leaks into the copy.
        assert_eq!(
            selection_text(&cells, (0, 0), (6, 2), pane),
            "hello\nworld\nther",
        );
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> CrosstermEvent {
        CrosstermEvent::Mouse(crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        })
    }

    #[test]
    fn drag_past_a_pane_edge_clamps_the_head_into_the_rect() {
        let mut app = offline_app();
        render_app_to_string(&mut app, 100, 28);
        let center = app.r_center;
        assert!(
            center.width > 4 && center.height > 4,
            "chat pane must render with room"
        );
        let anchor = (center.x + 2, center.y + 1);
        app.on_crossterm(mouse(
            MouseEventKind::Down(MouseButton::Left),
            anchor.0,
            anchor.1,
        ));
        assert_eq!(app.sel_rect, Some(center), "Down arms the chat pane rect");
        // Drag far past the pane's bottom-right corner, into the tree lane.
        app.on_crossterm(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            center.right() + 20,
            center.bottom() + 20,
        ));
        let (a, h) = app
            .selection
            .expect("drag promoted the arm to a live selection");
        assert_eq!(a.0, anchor.0, "anchor column preserved across the drag");
        assert_eq!(
            a.1,
            app.chat
                .nearest_transcript_row(anchor.1)
                .expect("rendered chat has transcript rows"),
            "anchor uses the nearest stable transcript row"
        );
        assert_eq!(
            h.0,
            center.right() - 1,
            "head column saturates at pane edge"
        );
        assert_eq!(
            h.1,
            app.chat
                .nearest_transcript_row(center.bottom() - 1)
                .expect("rendered chat has transcript rows"),
            "head row saturates at the transcript edge, never crossing into a sibling lane"
        );
    }

    #[test]
    fn down_on_title_or_splitter_arms_no_selection() {
        let mut app = offline_app();
        render_app_to_string(&mut app, 100, 28);
        let center = app.r_center;
        // Arm a selection inside the chat first…
        app.on_crossterm(mouse(
            MouseEventKind::Down(MouseButton::Left),
            center.x + 2,
            center.y + 1,
        ));
        assert!(
            app.sel_press.is_some() && app.sel_rect.is_some(),
            "chat Down arms a selection"
        );
        // …then a Down on the title row (row 0, button-free at column 0) must
        // clear the stale arm and arm nothing, so the click falls through.
        app.on_crossterm(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));
        assert!(
            app.sel_press.is_none() && app.sel_rect.is_none(),
            "title-row Down arms nothing and clears any prior arm"
        );
        // The dock splitter isn't drawn (pty inactive), so synthesize one: a
        // Down there must grab the splitter (dragging_term) and arm nothing.
        app.r_split_term = Rect::new(center.x, center.bottom(), center.width, 1);
        let sp = app.r_split_term;
        app.on_crossterm(mouse(
            MouseEventKind::Down(MouseButton::Left),
            sp.x + 1,
            sp.y,
        ));
        assert!(app.dragging_term, "splitter grab preserved");
        assert!(
            app.sel_press.is_none() && app.sel_rect.is_none(),
            "splitter Down arms no selection"
        );
    }

    #[test]
    fn file_rail_splits_only_for_visible_tray_with_enough_height() {
        let area = Rect::new(70, 1, 30, 28);
        let (tree, split, tray) = file_rail_rects(area, false, 8);
        assert_eq!(tree, area);
        assert_eq!(split, Rect::default());
        assert_eq!(tray, Rect::default());

        let (tree, split, tray) = file_rail_rects(area, true, 8);
        assert_eq!(tree.height + split.height + tray.height, area.height);
        assert_eq!(split.height, 1);
        assert_eq!(tray.height, 8);
        assert_eq!(tree.bottom(), split.y);
        assert_eq!(split.bottom(), tray.y);

        let tiny = Rect::new(70, 1, 30, 11);
        let (tree, split, tray) = file_rail_rects(tiny, true, 8);
        assert_eq!(tree, tiny);
        assert_eq!(split, Rect::default());
        assert_eq!(tray, Rect::default());
    }

    #[test]
    fn too_small_frame_clears_stale_mouse_geometry() {
        let mut app = offline_app();
        app.show_tree = true;
        render_app_to_string(&mut app, 100, 28);
        let old_tree = app.r_tree;
        assert!(old_tree.width > 0 && old_tree.height > 0);

        render_app_to_string(&mut app, 39, 7);
        assert_eq!(app.r_body, Rect::default());
        assert_eq!(app.r_tree, Rect::default());
        assert_eq!(app.r_tray, Rect::default());
        assert_eq!(app.r_split_tree, Rect::default());
        assert!(app.buttons.is_empty());

        app.on_crossterm(mouse(
            MouseEventKind::Down(MouseButton::Left),
            old_tree.x + 1,
            old_tree.y + 2,
        ));
        assert!(app.sel_press.is_none() && app.sel_rect.is_none());
        assert!(!app.dragging_tree && !app.dragging_sessions && !app.dragging_term);
    }

    #[test]
    fn too_small_frame_clears_stale_modal_hits() {
        let mut app = launch_app();
        render_app_to_string(&mut app, 80, 20);
        let old_hit = app.launch_hit[0].0;
        assert!(old_hit.x < 39 && old_hit.y < 7);

        render_app_to_string(&mut app, 39, 7);
        assert!(app.launch_hit.is_empty());
        app.on_crossterm(mouse(
            MouseEventKind::Down(MouseButton::Left),
            old_hit.x,
            old_hit.y,
        ));
        assert!(
            app.launch_open,
            "invisible stale launch row cannot activate"
        );
    }

    #[tokio::test]
    async fn todo_events_reveal_session_tray_and_stay_pinned_across_turns() {
        let mut app = offline_app();
        app.show_tree = true;
        let sid = AgentSessionId(uuid::Uuid::from_u128(1));
        let tid = ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(2));
        let cid = ocean_agent_sdk::ToolCallId(uuid::Uuid::from_u128(3));
        app.dispatch(Action::SessionBound(sid));
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            session_id: sid,
            turn_id: tid,
            model: None,
        })));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallStarted {
                session_id: sid,
                turn_id: tid,
                call: ocean_agent_sdk::ToolCall {
                    id: cid.clone(),
                    name: "todo".into(),
                    args_json: serde_json::json!({"action": "add", "text": "tray task"}),
                },
                started_at_ms: None,
            },
        )));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallFinished {
                session_id: sid,
                turn_id: tid,
                call_id: cid,
                result: ocean_agent_sdk::ToolResult {
                    ok: true,
                    output: "1 [ ] tray task\n".into(),
                    metadata_json: None,
                },
            },
        )));

        let screen = render_app_to_string(&mut app, 100, 28);
        assert!(!screen.contains("SESSION COMPONENT"));
        assert!(screen.contains("tray task"));
        assert!(app.right_rail_mode == RightRailMode::Files);
        assert!(
            !screen.contains("USAGE"),
            "visible Files choice is preserved"
        );
        assert!(app.r_tree.bottom() < app.r_tray.y);

        let anchor = (app.r_tray.x + 2, app.r_tray.y + 2);
        app.on_crossterm(mouse(
            MouseEventKind::Down(MouseButton::Left),
            anchor.0,
            anchor.1,
        ));
        assert_eq!(app.sel_rect, Some(app.r_tray));
        app.on_crossterm(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            app.r_tree.x + 1,
            app.r_tree.y,
        ));
        let (_, head) = app.selection.expect("tray drag selects inside tray");
        assert_eq!(
            head.1,
            usize::from(app.r_tray.y),
            "selection cannot enter file tree"
        );

        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            session_id: sid,
            turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(4)),
            model: None,
        })));
        let next_screen = render_app_to_string(&mut app, 100, 28);
        assert!(next_screen.contains("tray task"));
        assert_ne!(app.r_tray, Rect::default());
        assert_ne!(app.r_split_tray, Rect::default());
    }

    #[tokio::test]
    async fn usage_rail_close_survives_terminal_and_graph_tray_updates() {
        let mut app = offline_app();
        let sid = AgentSessionId(uuid::Uuid::from_u128(11));
        let tid = ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(12));
        let cid = ocean_agent_sdk::ToolCallId(uuid::Uuid::from_u128(13));
        app.dispatch(Action::SessionBound(sid));
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            session_id: sid,
            turn_id: tid,
            model: None,
        })));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallStarted {
                session_id: sid,
                turn_id: tid,
                call: ocean_agent_sdk::ToolCall {
                    id: cid.clone(),
                    name: "todo".into(),
                    args_json: serde_json::json!({"action": "add", "text": "keep hidden"}),
                },
                started_at_ms: None,
            },
        )));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallFinished {
                session_id: sid,
                turn_id: tid,
                call_id: cid,
                result: ocean_agent_sdk::ToolResult {
                    ok: true,
                    output: "1 [ ] keep hidden\n".into(),
                    metadata_json: None,
                },
            },
        )));
        assert!(app.show_tree, "new tray content reveals the mutable rail");
        assert!(app.right_rail_mode == RightRailMode::Usage);

        app.dispatch(Action::Navigate(Nav::Terminal));
        app.press(Btn::Tree);
        assert!(app.show_tree, "Files button first restores explicit Files");
        assert!(app.right_rail_mode == RightRailMode::Files);
        app.press(Btn::Tree);
        assert!(!app.show_tree, "second Files press closes the visible rail");
        app.dispatch(Action::Render);
        assert!(
            !app.show_tree,
            "terminal repaint must not reopen an explicitly hidden work rail"
        );

        app.dispatch(Action::Navigate(Nav::Graph));
        let clear_id = ocean_agent_sdk::ToolCallId(uuid::Uuid::from_u128(14));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallStarted {
                session_id: sid,
                turn_id: tid,
                call: ocean_agent_sdk::ToolCall {
                    id: clear_id.clone(),
                    name: "todo".into(),
                    args_json: serde_json::json!({"action": "clear"}),
                },
                started_at_ms: None,
            },
        )));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallFinished {
                session_id: sid,
                turn_id: tid,
                call_id: clear_id,
                result: ocean_agent_sdk::ToolResult {
                    ok: true,
                    output: "Todo list cleared.".into(),
                    metadata_json: None,
                },
            },
        )));
        assert!(!app.tray.is_visible(), "clear unmounts the tray");

        let remount_id = ocean_agent_sdk::ToolCallId(uuid::Uuid::from_u128(15));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallStarted {
                session_id: sid,
                turn_id: tid,
                call: ocean_agent_sdk::ToolCall {
                    id: remount_id,
                    name: "todo".into(),
                    args_json: serde_json::json!({"action": "add", "text": "graph update"}),
                },
                started_at_ms: None,
            },
        )));
        assert!(app.tray.is_visible(), "fresh update remounts the tray");
        assert!(app.center == Center::Graph);
        assert!(
            !app.show_tree,
            "Graph tray updates must respect the explicit work-rail dismissal"
        );

        app.dispatch(Action::Navigate(Nav::Files));
        assert!(app.show_tree, "explicit Files navigation reopens the rail");
        assert!(
            !app.tree_auto_reveal_suppressed,
            "explicit reopen resets the dismissal latch"
        );
    }

    #[tokio::test]
    async fn stale_session_todo_event_cannot_mount_tray() {
        let mut app = offline_app();
        app.show_tree = true;
        app.dispatch(Action::SessionBound(AgentSessionId(uuid::Uuid::from_u128(
            1,
        ))));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallStarted {
                session_id: AgentSessionId(uuid::Uuid::from_u128(9)),
                turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(2)),
                call: ocean_agent_sdk::ToolCall {
                    id: ocean_agent_sdk::ToolCallId(uuid::Uuid::from_u128(3)),
                    name: "todo".into(),
                    args_json: serde_json::json!({"action": "add", "text": "leak"}),
                },
                started_at_ms: None,
            },
        )));
        let screen = render_app_to_string(&mut app, 100, 28);
        assert!(!screen.contains("SESSION COMPONENT"));
        assert_eq!(app.r_tray, Rect::default());
    }

    #[test]
    fn rail_drag_limits_count_only_the_visible_opposite_rail() {
        let mut app = offline_app();
        app.show_sessions = true;
        app.show_tree = true;
        render_app_to_string(&mut app, 140, 28);
        let body_w = app.r_body.width;
        let with_tree = max_rail_width(body_w, Some(app.tree_w));
        let session_split = app.r_split_sessions;
        app.on_crossterm(mouse(
            MouseEventKind::Down(MouseButton::Left),
            session_split.x,
            session_split.y + 1,
        ));
        app.on_crossterm(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            app.r_body.right(),
            session_split.y + 1,
        ));
        assert_eq!(app.sessions_w, with_tree);
        app.on_crossterm(mouse(
            MouseEventKind::Up(MouseButton::Left),
            app.r_body.right(),
            session_split.y + 1,
        ));

        app.show_tree = false;
        render_app_to_string(&mut app, 140, 28);
        let without_tree = max_rail_width(app.r_body.width, None);
        let session_split = app.r_split_sessions;
        app.on_crossterm(mouse(
            MouseEventKind::Down(MouseButton::Left),
            session_split.x,
            session_split.y + 1,
        ));
        app.on_crossterm(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            app.r_body.right(),
            session_split.y + 1,
        ));
        assert_eq!(app.sessions_w, without_tree);
        assert!(without_tree > with_tree);
    }

    #[test]
    fn tree_drag_limit_counts_visible_sessions() {
        let mut app = offline_app();
        app.show_sessions = true;
        app.show_tree = true;
        render_app_to_string(&mut app, 140, 28);
        let expected = max_rail_width(app.r_body.width, Some(app.sessions_w));
        let split = app.r_split_tree;
        app.on_crossterm(mouse(
            MouseEventKind::Down(MouseButton::Left),
            split.x,
            split.y + 1,
        ));
        app.on_crossterm(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            app.r_body.x,
            split.y + 1,
        ));
        assert_eq!(app.tree_w, expected);
    }

    fn entry(id: &str, provider: &str, ready: bool) -> ModelEntry {
        ModelEntry {
            id: id.into(),
            provider: provider.into(),
            label: id.into(),
            ready,
            tier: None,
            group: String::new(),
            local: None,
            facts: None,
            effort_levels: Vec::new(),
        }
    }

    #[test]
    fn picker_orders_ready_models_first() {
        let ordered = order_models(vec![
            entry("glm-4.6", "glm", false),
            entry("deepseek-v4-pro", "deepseek", true),
            entry("gemini-2.0-flash", "google", false),
            entry("gpt-5.5", "openai-codex", true),
        ]);
        let ids: Vec<&str> = ordered.iter().map(|e| e.id.as_str()).collect();
        // Ready first, original order preserved within each half.
        assert_eq!(
            ids,
            vec!["deepseek-v4-pro", "gpt-5.5", "glm-4.6", "gemini-2.0-flash"]
        );
    }

    #[test]
    fn models_picker_toggle_preserves_qualified_selection_and_disables_unavailable() {
        let mut app = offline_app();
        app.models_open = true;
        let mut catalog: crate::shell::client::ModelsResponse =
            serde_json::from_value(serde_json::json!({
                "current": {"model":"same","route":"p/same"},
                "picker": [{"group":"Hosted","models":[
                    {"id":"p/old","provider":"p","label":"Old","tier":"legacy"},
                    {"id":"p/new","provider":"p","label":"New","tier":"featured"},
                    {"id":"p/same","provider":"p","label":"Current","effort_levels":["high"]},
                    {"id":"p/normal","provider":"p","label":"Normal","tier":"standard"}
                ]},{"group":"Local","models":[
                    {"id":"mesh/hot","provider":"mesh","label":"Hot","tier":"internal","local":{"loaded":true}},
                    {"id":"mesh/cold","provider":"mesh","label":"Cold","local":{"loaded":false,"endpoint":"studio"}}
                ]}],
                "routes": [
                    {"id":"p/same","provider":"p","label":"Duplicate"},
                    {"id":"q/same","provider":"q","label":"Other","tier":"internal"},
                    {"id":"q/off","provider":"q","label":"Offline","ready":false}
                ]
            })).unwrap();
        app.dispatch(Action::ModelsLoaded(catalog.clone()));
        fn ids(app: &App) -> Vec<&str> {
            app.models_entries.iter().map(|e| e.id.as_str()).collect()
        }
        let default = ["p/new", "p/same", "p/normal", "mesh/hot"];
        assert_eq!(ids(&app), default);
        assert_eq!(app.models_sel, 1);
        assert!(render_app_to_string(&mut app, 100, 40).contains("a show all"));
        models_press(&mut app, 'a');
        assert!(app.models_hit.is_empty());
        assert_eq!(
            ids(&app),
            [
                "p/old",
                "p/new",
                "p/same",
                "p/normal",
                "mesh/hot",
                "mesh/cold",
                "q/same",
                "q/off"
            ]
        );
        assert_eq!(app.models_sel, 2);
        assert_eq!(app.highlighted_effort_levels(), ["high"]);
        assert!(render_app_to_string(&mut app, 100, 40).contains("a show fewer"));
        catalog
            .routes
            .as_mut()
            .unwrap()
            .insert(0, entry("q/extra", "q", true));
        let (rect, _) = app
            .models_hit
            .iter()
            .find(|(_, index)| *index == 6)
            .copied()
            .unwrap();
        app.models_mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.models_sel, 6);
        app.dispatch(Action::ModelsLoaded(catalog));
        assert!(app.models_hit.is_empty());
        assert_eq!(ids(&app)[app.models_sel], "q/same");
        models_press(&mut app, 'j');
        assert_eq!(ids(&app)[app.models_sel], "q/off");
        models_press(&mut app, ' ');
        assert!(app.models_open);
        assert!(app.model_override.is_none());
        models_press(&mut app, 'a');
        assert_eq!(ids(&app), default);
        assert_eq!(app.models_sel, 1);
    }

    #[test]
    fn models_picker_empty_picker_and_older_daemon_fallback() {
        let mut app = offline_app();
        app.models_open = true;
        let mut catalog: crate::shell::client::ModelsResponse =
            serde_json::from_value(serde_json::json!({
                "current":{"model":"bare","route":"p/bare"},
                "picker":[],
                "routes":[{"id":"p/bare","provider":"p","label":"Qualified"}],
                "models":[{"id":"bare","provider":"p","label":"Bare"}]
            }))
            .unwrap();
        app.dispatch(Action::ModelsLoaded(catalog.clone()));
        assert!(app.models_entries.is_empty());
        catalog.picker = None;
        app.dispatch(Action::ModelsLoaded(catalog.clone()));
        assert_eq!(app.models_entries[0].id, "p/bare");
        catalog.routes = None;
        app.dispatch(Action::ModelsLoaded(catalog));
        assert_eq!(app.models_current, "bare");
        assert_eq!(app.models_entries[0].id, "bare");
    }

    #[test]
    fn models_picker_renders_and_orders_local_state() {
        let mut app = offline_app();
        app.models_open = true;
        let response: crate::shell::client::ModelsResponse =
            serde_json::from_value(serde_json::json!({
                "current": {"model": "cloud"},
                "models": [],
                "picker": [
                    {"group": "Local", "models": [
                        {"id": "short", "provider": "ollama", "label": "A short",
                         "local": {"loaded": true, "context_window": 8192}},
                        {"id": "unknown", "provider": "ollama", "label": "B unknown",
                         "local": {"loaded": null, "context_window": 262144}},
                        {"id": "cold", "provider": "ollama", "label": "a cold",
                         "local": {"loaded": false, "size_bytes": 36_000_000_000u64,
                                   "context_window": 1048576}},
                        {"id": "hot", "provider": "ollama", "label": "Z hot",
                         "local": {"loaded": true, "context_window": 1048576,
                                   "endpoint": "local", "expires_at": null}},
                        {"id": "edge", "provider": "ollama", "label": "Y edge",
                         "local": {"loaded": true, "context_window": 32768}},
                        {"id": "legacy", "provider": "ollama", "label": "C legacy"}
                    ]},
                    {"group": "Cloud", "models": [
                        {"id": "cloud", "provider": "cloud", "label": "Cloud model"}
                    ]}
                ]
            }))
            .expect("picker payload");
        app.dispatch(Action::ModelsLoaded(response));
        models_press(&mut app, 'a');

        let screen = render_app_to_string(&mut app, 100, 40);
        let rows: Vec<_> = screen
            .lines()
            .filter(|line| {
                line.contains("edge")
                    || line.contains("hot")
                    || line.contains("cold")
                    || line.contains("unknown")
                    || line.contains("legacy")
                    || line.contains("short")
            })
            .collect();
        let expected = [
            "Y edge  ● loaded · 32K",
            "Z hot  ● loaded · 1M",
            "a cold  ○ not loaded · 36 GB · 1M",
            "B unknown  256K",
            "C legacy",
            "A short  ● loaded · 8K",
        ];
        assert_eq!(rows.len(), expected.len(), "{screen}");
        for (row, expected) in rows.iter().zip(expected) {
            assert!(row.contains(expected), "expected {expected} in {row}");
        }

        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 40))
            .expect("test terminal");
        terminal
            .draw(|frame| app.draw_models(frame))
            .expect("draw models");
        let cells = &terminal.backend().buffer().content;
        assert!(cells
            .iter()
            .any(|c| c.symbol() == "●" && c.fg == theme::GREEN));
        assert!(cells
            .iter()
            .any(|c| c.symbol() == "○" && c.fg == theme::COMMENT));
    }

    #[test]
    fn models_picker_footer_tells_the_facts_of_the_highlighted_model() {
        let mut app = offline_app();
        app.models_open = true;
        app.models_entries = serde_json::from_value(serde_json::json!([
            {"id": "a/priced", "provider": "a", "label": "Priced",
             "facts": {"context_window": 1_000_000, "max_output_tokens": 128_000,
                       "price": {"input": 0.1, "cached_input": 0.01, "output": 50.0}}},
            {"id": "a/unpriced", "provider": "a", "label": "Unpriced",
             "facts": {"context_window": 272_000, "price": null}},
            {"id": "openai-compatible/m", "provider": "openai-compatible", "label": "Gateway",
             "local": {"context_window": 131_072, "price": {"input": 0.15, "output": 0.6}}},
            {"id": "a/older-daemon", "provider": "a", "label": "Older daemon"}
        ]))
        .unwrap();
        for (index, line) in [
            "1.0m context · API price $0.10 in, $50.00 out per 1M tokens",
            "272k context",
            "API price $0.15 in, $0.60 out per 1M tokens",
            "",
        ]
        .into_iter()
        .enumerate()
        {
            app.models_sel = index;
            let screen = render_app_to_string(&mut app, 100, 40);
            assert!(screen.contains(line), "{screen}");
            for fact in ["context", "API price"] {
                assert_eq!(screen.contains(fact), line.contains(fact), "{screen}");
            }
            assert!(screen.contains("thinking: default"), "{screen}");
        }
    }

    fn models_preload_fixture() -> App {
        let mut app = offline_app();
        app.models_open = true;
        app.models_entries = serde_json::from_value(serde_json::json!([
            {"id": "mesh/glm-4.7-flash@studio", "provider": "mesh", "label": "GLM 4.7 Flash · studio",
             "local": {"endpoint": "studio", "loaded": false, "context_window": 1048576}},
            {"id": "mesh/qwen4-uncensored@studio", "provider": "mesh", "label": "Qwen4 Uncensored · studio",
             "local": {"endpoint": "studio", "loaded": true}},
            {"id": "ollama/other", "provider": "ollama", "label": "Other",
             "local": {"endpoint": "local", "loaded": true}},
            {"id": "openai/cloud", "provider": "openai", "label": "Cloud"},
            {"id": "llama-cpp/model", "provider": "llama-cpp", "label": "Llama",
             "local": {"endpoint": "local", "loaded": false}},
            {"id": "mesh/unknown@studio", "provider": "mesh", "label": "Unknown",
             "local": {"endpoint": "studio", "loaded": null}}
        ])).unwrap();
        // State-machine tests handle daemon actions explicitly. Keep spawned
        // requests away from the local operator key and any listening service.
        app.client = DaemonClient::new("mock://127.0.0.1").unwrap();
        app
    }

    fn models_press(app: &mut App, key: char) {
        app.models_key(crossterm::event::KeyEvent::new(
            KeyCode::Char(key),
            crossterm::event::KeyModifiers::NONE,
        ));
    }

    mod alerts;
    mod connect;
    mod devices;
    mod editor;
    mod flow;
    mod goal;
    mod inspect;
    mod logout;
    mod model_pull;
    mod open_chat;
    mod provider_wait;
    mod rename;
    mod rewind;

    #[tokio::test]
    async fn models_picker_confirms_what_the_endpoint_may_unload() {
        let mut app = models_preload_fixture();
        models_press(&mut app, 'l');
        let expected = "Load glm-4.7-flash on studio? studio has qwen4-uncensored loaded; Ollama may unload it. y/n";
        assert_eq!(app.models_load_confirm.as_ref().unwrap().1, expected);
        let screen = render_app_to_string(&mut app, 100, 40);
        // The confirmation wraps at the picker edge with all its words visible.
        assert!(screen.contains("Load glm-4.7-flash on studio? studio has qwen4-uncensored"));
        assert!(screen.contains("loaded; Ollama may unload it. y/n"));
        assert!(app.models_preloads.is_empty());
        models_press(&mut app, 'n');
        assert!(app.models_load_confirm.is_none());
        assert!(app.models_preloads.is_empty());
        models_press(&mut app, 'l');
        models_press(&mut app, 'y');
        assert!(app
            .models_preloads
            .contains_key("mesh/glm-4.7-flash@studio"));
    }

    #[tokio::test]
    async fn models_picker_loads_idle_endpoint_and_renders_catalog_progress() {
        let mut app = models_preload_fixture();
        app.models_entries.remove(1);
        let route = "mesh/glm-4.7-flash@studio";
        assert!(render_app_to_string(&mut app, 100, 40).contains("l load"));
        models_press(&mut app, 'l');
        assert!(app.models_load_confirm.is_none());
        assert!(app.models_preloads.contains_key(route));
        assert!(render_app_to_string(&mut app, 100, 40).contains("◌ loading…"));

        app.dispatch(Action::ModelLoadStarted {
            route: route.into(),
            result: Ok(()),
        });
        let first_poll = app.models_next_poll;
        app.models_poll_loads(first_poll - Duration::from_millis(1));
        assert!(!app.models_polling);
        app.models_poll_loads(first_poll);
        assert!(app.models_polling);
        assert_eq!(app.models_next_poll, first_poll + Duration::from_secs(3));

        let catalog = serde_json::from_value(serde_json::json!({
            "current": {"model": "other"},
            "picker": [{"group": "Local", "models": [
                {"id": route, "provider": "mesh", "label": "GLM 4.7 Flash · studio",
                 "local": {"endpoint": "studio", "loaded": true, "context_window": 1048576}}
            ]}]
        }))
        .unwrap();
        app.dispatch(Action::ModelLoadPolled(Ok(catalog)));
        assert!(app.models_preloads.is_empty());
        let screen = render_app_to_string(&mut app, 100, 40);
        assert!(screen.contains("● loaded · 1M"));
        assert!(!screen.contains("◌ loading…"));
        app.models_poll_loads(first_poll + Duration::from_secs(3));
        assert!(!app.models_polling);
    }

    #[test]
    fn models_picker_reports_load_refusals_and_errors() {
        let mut app = models_preload_fixture();
        for (index, reason) in [
            (1, "This model is already loaded."),
            (3, "Hosted models cannot be loaded here."),
            (4, "Loading is only supported for Ollama models."),
            (5, "Ollama load state is unavailable for this model."),
        ] {
            app.models_sel = index;
            models_press(&mut app, 'l');
            assert!(app.models_preloads.is_empty());
            assert!(render_app_to_string(&mut app, 100, 40).contains(reason));
        }
        let route = "mesh/glm-4.7-flash@studio".to_owned();
        app.dispatch(Action::ModelLoadStarted {
            route: route.clone(),
            result: Ok(()),
        });
        let deadline = app.models_preloads[&route].unwrap();
        assert!(app.models_poll_loads(deadline));
        assert!(app.models_preloads.is_empty());
        assert!(!app.models_polling);
        assert!(render_app_to_string(&mut app, 100, 40).contains("within 3 minutes"));

        let error = "This endpoint is already loading a model.";
        app.models_preloads.insert(route.clone(), None);
        app.dispatch(Action::ModelLoadStarted {
            route,
            result: Err(error.into()),
        });
        assert!(app.models_preloads.is_empty());
        assert!(render_app_to_string(&mut app, 100, 40).contains(error));
    }

    #[test]
    fn thinking_cycles_only_catalog_levels_and_wraps() {
        // A route offering the full vocabulary keeps the legacy cycle.
        let full: Vec<String> = ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut cur = None;
        let mut seen = vec![thinking_label(cur)];
        for _ in 0..7 {
            cur = cycle_thinking(cur, 1, &full);
            seen.push(thinking_label(cur));
        }
        assert_eq!(
            seen,
            vec!["default", "off", "minimal", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(cycle_thinking(cur, 1, &full), None, "max wraps to default");
        assert_eq!(
            thinking_label(cycle_thinking(None, -1, &full)),
            "max",
            "default wraps backward to max"
        );

        // A collapsed route (DeepSeek shape) offers only its real choices;
        // unsupported and folded levels are absent in both directions.
        let deepseek: Vec<String> = ["off", "high", "max"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut cur = None;
        let mut walk = vec![thinking_label(cur)];
        for _ in 0..4 {
            cur = cycle_thinking(cur, 1, &deepseek);
            walk.push(thinking_label(cur));
        }
        assert_eq!(walk, vec!["default", "off", "high", "max", "default"]);
        for level in ["minimal", "low", "medium", "xhigh"] {
            assert!(
                !walk.contains(&level),
                "{level} must never be offered for a collapsed route"
            );
        }

        // A single-level route (Kimi K3 shape) toggles default ↔ max.
        let k3: Vec<String> = vec!["max".into()];
        assert_eq!(
            thinking_label(cycle_thinking(None, 1, &k3)),
            "max",
            "single-level route offers its one level"
        );
        assert_eq!(cycle_thinking(Some(ThinkingLevel::Max), 1, &k3), None);
        assert_eq!(
            thinking_label(cycle_thinking(None, -1, &k3)),
            "max",
            "backward from default wraps within the offered set"
        );
    }

    #[test]
    fn thinking_cycle_without_catalog_offers_only_default() {
        // Empty list = the route's encoder sends no effort parameter
        // (MiniMax, Kimi K2.x, GPT-4o, Gemini 2.0 Flash) or the catalog has
        // not loaded: `default` is the only honest choice.
        let empty: Vec<String> = vec![];
        assert_eq!(cycle_thinking(None, 1, &empty), None);
        assert_eq!(cycle_thinking(None, -1, &empty), None);
        assert_eq!(cycle_thinking(Some(ThinkingLevel::High), 1, &empty), None);
        // Unknown catalog names (forward compatibility) are skipped, not guessed.
        let future: Vec<String> = vec!["ultra".into(), "high".into()];
        assert_eq!(
            thinking_label(cycle_thinking(None, 1, &future)),
            "high",
            "unknown effort names are skipped"
        );
    }

    #[test]
    fn models_picker_cycling_uses_the_highlighted_entrys_levels() {
        let mut app = offline_app();
        app.models_open = true;
        app.models_entries = vec![
            ModelEntry {
                effort_levels: vec!["max".into()],
                ..entry("kimi-k3", "kimi", true)
            },
            entry("glm-4.6", "zhipu", true),
        ];
        app.models_sel = 0;
        // Highlighting K3: only default ↔ max.
        app.models_key(crossterm::event::KeyEvent::new(
            KeyCode::Right,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(app.staged_model_thinking(), Some(ThinkingLevel::Max));
        assert_eq!(app.thinking_override, None, "cycling remains staged");
        app.models_key(crossterm::event::KeyEvent::new(
            KeyCode::Right,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(
            app.staged_model_thinking(),
            None,
            "wraps within the offered set"
        );
        assert_eq!(app.thinking_override, None);

        // Highlighting a no-effort route: cycling offers nothing but default.
        app.models_sel = 1;
        app.models_key(crossterm::event::KeyEvent::new(
            KeyCode::Right,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(
            app.staged_model_thinking(),
            None,
            "no effort control for routes without an effort parameter"
        );
    }

    #[test]
    fn models_picker_discards_unapplied_effort_on_escape_and_outside_click() {
        let mut app = offline_app();
        app.thinking_override = Some(ThinkingLevel::High); // valid for active DeepSeek
        app.models_entries = vec![
            ModelEntry {
                effort_levels: vec!["off".into(), "high".into(), "max".into()],
                ..entry("deepseek-v4-pro", "deepseek", true)
            },
            ModelEntry {
                effort_levels: vec![
                    "off".into(),
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "xhigh".into(),
                    "max".into(),
                ],
                ..entry("gpt-5.6-sol", "openai", true)
            },
        ];

        let stage_medium_for_gpt = |app: &mut App| {
            app.models_open = true;
            app.models_thinking_override = Some(app.thinking_override);
            app.models_sel = 1;
            // high → xhigh → max → default → off → low → medium
            for _ in 0..6 {
                app.models_key(crossterm::event::KeyEvent::new(
                    KeyCode::Right,
                    crossterm::event::KeyModifiers::NONE,
                ));
            }
            assert_eq!(app.staged_model_thinking(), Some(ThinkingLevel::Medium));
            assert_eq!(app.thinking_override, Some(ThinkingLevel::High));
        };

        stage_medium_for_gpt(&mut app);
        app.models_key(crossterm::event::KeyEvent::new(
            KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(app.thinking_override, Some(ThinkingLevel::High));
        assert_eq!(app.models_thinking_override, None);

        stage_medium_for_gpt(&mut app);
        app.models_mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        assert!(!app.models_open);
        assert_eq!(app.thinking_override, Some(ThinkingLevel::High));
        assert_eq!(app.models_thinking_override, None);
    }

    #[test]
    fn models_picker_footer_matches_the_effective_effort_on_apply() {
        let mut app = offline_app();
        app.models_open = true;
        app.models_entries = vec![entry("glm-4.6", "zhipu", true)];
        app.thinking_override = Some(ThinkingLevel::High);
        app.models_thinking_override = Some(Some(ThinkingLevel::High));

        let screen = render_app_to_string(&mut app, 100, 40);
        assert!(
            screen.contains("thinking: default"),
            "unsupported staged effort previews the same default that Apply commits: {screen}"
        );
        assert!(!screen.contains("thinking: high"));
    }

    #[test]
    fn applying_a_model_snaps_an_unoffered_thinking_level_to_default() {
        let mut app = offline_app();
        app.models_entries = vec![
            ModelEntry {
                effort_levels: vec!["off".into(), "high".into(), "max".into()],
                ..entry("deepseek-v4-pro", "deepseek", true)
            },
            ModelEntry {
                effort_levels: vec![
                    "off".into(),
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "xhigh".into(),
                    "max".into(),
                ],
                ..entry("gpt-5.6-sol", "openai", true)
            },
        ];
        app.thinking_override = Some(ThinkingLevel::Medium);
        app.models_sel = 0; // DeepSeek: medium is folded away
        app.models_apply();
        assert_eq!(
            app.thinking_override, None,
            "a level the encoder folds must not ride the applied model"
        );

        app.thinking_override = Some(ThinkingLevel::Medium);
        app.models_sel = 1; // GPT-5.6: medium is offered
        app.models_apply();
        assert_eq!(
            app.thinking_override,
            Some(ThinkingLevel::Medium),
            "an offered level rides the applied model unchanged"
        );
    }

    /// Build an `App` against a throwaway workspace root. `DaemonClient::new`
    /// only constructs a reqwest client; it does not connect.
    fn launch_app() -> App {
        let client = DaemonClient::new("http://127.0.0.1:1")
            .expect("DaemonClient builds without connecting");
        // The name must be unique per call, not just per process: the test
        // binary is one pid, so a wall-clock-only suffix let two parallel
        // tests share a workspace whenever the clock was too coarse to
        // separate them; one test's cleanup then deleted the other's dir
        // mid-run (CI saw the pty spawn fail ENOENT, then `remove_dir_all`
        // panic NotFound). The counter is the within-run guarantee; pid and
        // nanos keep separate runs apart.
        static WORKSPACE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = WORKSPACE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "ocean-tui-login-test-{}-{}-{}",
            std::process::id(),
            seq,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&root).expect("scratch workspace creates");
        App::new(client, root.to_string_lossy().into_owned())
    }

    /// Parallel `launch_app` calls must never share a workspace: a shared
    /// name let one test's cleanup delete another's dir mid-run (the CI
    /// `a_live_shell_alone_does_not_shorten_the_repaint_clock` NotFound flake).
    #[test]
    fn launch_app_gives_parallel_tests_distinct_workspaces() {
        let mut joins = Vec::new();
        for _ in 0..8 {
            joins.push(std::thread::spawn(|| launch_app().workspace_root));
        }
        let roots: Vec<String> = joins
            .into_iter()
            .map(|j| j.join().expect("launch_app thread"))
            .collect();
        let mut unique = roots.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), roots.len(), "workspace roots must be unique");
        for root in &roots {
            let _ = std::fs::remove_dir_all(root);
        }
    }

    /// Most existing tests exercise an already-open workbench rather than the
    /// startup chooser.
    fn offline_app() -> App {
        let mut app = launch_app();
        app.launch_open = false;
        app
    }

    fn finished_agent_event(session_id: AgentSessionId, turn_id: uuid::Uuid) -> Action {
        Action::AgentEvent(Box::new(AgentTurnEvent::TurnFinished {
            session_id,
            turn_id: ocean_agent_sdk::AgentTurnId(turn_id),
            status: ocean_agent_sdk::AgentTurnStatus::Completed,
            error: None,
            stop_reason: None,
            model_rounds: None,
            wall_ms: None,
            output_tokens: None,
            input_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: None,
            tokens_per_second: None,
            context_usage: None,
        }))
    }

    #[tokio::test]
    async fn new_session_cancels_exact_request_and_ignores_other_terminal_ids() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(13));
        let active = uuid::Uuid::from_u128(1301);
        let other = uuid::Uuid::from_u128(1302);
        app.session_id = Some(session_id);
        app.session_binding_generation = 7;
        app.active_request_id = Some(active);
        app.chat.seed_pending_submission_for_test(13);

        app.dispatch(Action::RequestNewSession { cwd: None });
        assert_eq!(
            app.session_id,
            Some(session_id),
            "the old session stays bound"
        );
        let pending = app
            .pending_new_session
            .as_ref()
            .expect("new-session intent");
        assert_eq!(pending.request_id, Some(active));
        assert!(
            pending.cancel_attempts > 0,
            "cancel targets the authoritative request id"
        );

        app.dispatch(finished_agent_event(session_id, other));
        assert_eq!(
            app.session_id,
            Some(session_id),
            "unrelated finishes cannot unbind"
        );

        app.dispatch(finished_agent_event(session_id, active));
        assert_eq!(app.session_id, None, "matching TurnFinished settles /new");
        assert!(app.pending_new_session.is_none());
    }

    #[tokio::test]
    async fn new_session_handles_finish_before_turn_acknowledgement() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(14));
        let turn_id = uuid::Uuid::from_u128(1401);
        app.session_id = Some(session_id);
        app.session_binding_generation = 9;
        app.active_request_id = Some(turn_id);
        app.chat.seed_pending_submission_for_test(14);

        // The authoritative terminal wins the race, but Chat retains the turn
        // tag until its POST acknowledgement identifies which request finished.
        app.dispatch(finished_agent_event(session_id, turn_id));
        assert_eq!(app.session_id, Some(session_id));
        app.dispatch(Action::RequestNewSession { cwd: None });
        assert_eq!(app.session_id, Some(session_id));
        assert_eq!(
            app.pending_new_session.as_ref().unwrap().request_id,
            None,
            "the already-cleared app request id is not guessed"
        );

        app.dispatch(Action::TurnAccepted {
            submission_id: 14,
            turn_id: ocean_agent_sdk::AgentTurnId(turn_id),
        });
        assert_eq!(
            app.session_id, None,
            "ACK correlates the stored terminal event"
        );
        assert!(app.pending_new_session.is_none());
    }

    #[tokio::test]
    async fn new_session_arms_cancellation_until_pre_ack_turn_identity_arrives() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(141));
        let turn_id = uuid::Uuid::from_u128(14101);
        app.session_id = Some(session_id);
        app.session_binding_generation = 19;
        app.chat.seed_pending_submission_for_test(141);

        app.dispatch(Action::RequestNewSession { cwd: None });
        assert_eq!(app.session_id, Some(session_id));
        assert_eq!(app.pending_new_session.as_ref().unwrap().request_id, None);

        app.dispatch(Action::TurnAccepted {
            submission_id: 141,
            turn_id: ocean_agent_sdk::AgentTurnId(turn_id),
        });
        let pending = app.pending_new_session.as_ref().unwrap();
        assert_eq!(pending.request_id, Some(turn_id));
        assert!(
            pending.cancel_attempts > 0,
            "ACK supplies the exact cancel target"
        );
        assert_eq!(app.session_id, Some(session_id), "ACK alone never unbinds");
    }

    #[tokio::test]
    async fn new_session_cancels_when_pre_ack_turn_started_arrives() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(142));
        let turn_id = uuid::Uuid::from_u128(14201);
        app.session_id = Some(session_id);
        app.session_binding_generation = 20;
        app.chat.seed_pending_submission_for_test(142);

        app.dispatch(Action::RequestNewSession { cwd: None });
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            session_id,
            turn_id: ocean_agent_sdk::AgentTurnId(turn_id),
            model: None,
        })));

        let pending = app.pending_new_session.as_ref().unwrap();
        assert_eq!(pending.request_id, Some(turn_id));
        assert!(
            pending.cancel_attempts > 0,
            "TurnStarted supplies the exact cancel target"
        );
        assert_eq!(
            app.session_id,
            Some(session_id),
            "TurnStarted is not settlement"
        );
    }

    #[tokio::test]
    async fn exhausted_new_session_sync_keeps_old_binding_and_repeated_new_retries() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(143));
        app.session_id = Some(session_id);
        app.session_binding_generation = 22;
        app.chat.adopt_active_turn();
        app.pending_new_session = Some(PendingNewSession {
            generation: 1,
            session_id: Some(session_id),
            binding_generation: 22,
            request_id: None,
            cancel_attempts: 3,
            cancel_in_flight: false,
            sync_in_flight: true,
            sync_retry_count: 5,
            reconciliation_paused: false,
            cwd: None,
            settled: false,
        });

        app.dispatch(Action::NewSessionSyncFinished {
            generation: 1,
            session_id,
            binding_generation: 22,
            result: Err(crate::shell::action::CompactFailure {
                message: "session has an active operation".into(),
                transcript_may_have_changed: false,
            }),
        });
        assert_eq!(app.session_id, Some(session_id));
        let pending = app.pending_new_session.as_ref().unwrap();
        assert!(
            !pending.sync_in_flight,
            "automatic retries stop at the bound"
        );
        assert!(!pending.settled, "failed sync never proves idle");
        assert!(app.status.contains("press /new to retry"));

        app.dispatch(Action::RequestNewSession { cwd: None });
        let pending = app.pending_new_session.as_ref().unwrap();
        assert!(!pending.reconciliation_paused);
        assert!(
            pending.sync_in_flight,
            "explicit /new resumes reconciliation"
        );
    }

    #[tokio::test]
    async fn failed_new_session_cancel_retries_are_bounded_and_user_retry_rearms_them() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(144));
        let request_id = uuid::Uuid::from_u128(14401);
        app.session_id = Some(session_id);
        app.session_binding_generation = 25;
        app.active_request_id = Some(request_id);
        app.chat.adopt_active_turn();

        app.dispatch(Action::RequestNewSession { cwd: None });
        let generation = app.pending_new_session.as_ref().unwrap().generation;
        for expected_attempt in 1..=MAX_NEW_SESSION_CANCEL_ATTEMPTS {
            let pending = app.pending_new_session.as_ref().unwrap();
            assert_eq!(pending.cancel_attempts, expected_attempt);
            assert!(pending.cancel_in_flight);
            app.dispatch(Action::NewSessionCancelFinished {
                generation,
                session_id,
                binding_generation: 25,
                request_id,
                result: Err("cancel transport failed".into()),
            });
            assert!(app.pending_new_session.as_ref().unwrap().sync_in_flight);
            app.pending_new_session.as_mut().unwrap().sync_retry_count = 5;
            app.dispatch(Action::NewSessionSyncFinished {
                generation,
                session_id,
                binding_generation: 25,
                result: Err(crate::shell::action::CompactFailure {
                    message: "session remains active".into(),
                    transcript_may_have_changed: false,
                }),
            });
            let pending = app.pending_new_session.as_ref().unwrap();
            if expected_attempt < MAX_NEW_SESSION_CANCEL_ATTEMPTS {
                assert_eq!(pending.cancel_attempts, expected_attempt + 1);
                assert!(pending.cancel_in_flight);
            } else {
                assert_eq!(pending.cancel_attempts, expected_attempt);
                assert!(!pending.cancel_in_flight);
                assert!(!pending.sync_in_flight);
                assert!(pending.reconciliation_paused);
            }
        }

        app.dispatch(Action::RequestNewSession { cwd: None });
        let pending = app.pending_new_session.as_ref().unwrap();
        assert_eq!(pending.cancel_attempts, 1);
        assert!(
            pending.cancel_in_flight,
            "explicit /new rearms cancellation"
        );
    }

    #[test]
    fn failed_project_switch_after_fenced_settlement_still_clears_chat_busy() {
        let mut app = offline_app();
        let root = std::env::temp_dir().join(format!("ocean-new-settle-{}", std::process::id()));
        let target = root.join("target");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let file = root.join("note.txt");
        std::fs::write(&file, "original").unwrap();
        app.workspace_root = root.to_string_lossy().into_owned();
        app.editor.set_root(root.clone());
        app.editor.open(file);
        app.editor.focused = true;
        app.editor.handle_key(crossterm::event::KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ));
        app.editor.handle_paste("changed");
        app.session_id = Some(AgentSessionId(uuid::Uuid::from_u128(145)));
        app.chat.adopt_active_turn();
        app.pending_new_session = Some(PendingNewSession {
            generation: 4,
            session_id: app.session_id,
            binding_generation: app.session_binding_generation,
            request_id: None,
            cancel_attempts: 0,
            cancel_in_flight: false,
            sync_in_flight: false,
            sync_retry_count: 0,
            reconciliation_paused: false,
            cwd: Some(target),
            settled: true,
        });

        app.dispatch(Action::NewSession);

        assert!(app.session_id.is_none());
        assert!(app.pending_new_session.is_none());
        assert!(!app.chat.is_busy());
        assert_eq!(app.workspace_root, root.to_string_lossy().into_owned());
        assert!(app.status.contains("modified editor tabs"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn stale_old_session_finish_and_sync_cannot_unbind_a_new_binding() {
        let mut app = offline_app();
        let old_session = AgentSessionId(uuid::Uuid::from_u128(151));
        let new_session = AgentSessionId(uuid::Uuid::from_u128(152));
        app.session_id = Some(old_session);
        app.session_binding_generation = 21;
        app.chat.adopt_active_turn();
        app.pending_new_session = Some(PendingNewSession {
            generation: 1,
            session_id: Some(old_session),
            binding_generation: 21,
            request_id: Some(uuid::Uuid::from_u128(15101)),
            cancel_attempts: 3,
            cancel_in_flight: false,
            sync_in_flight: true,
            sync_retry_count: 0,
            reconciliation_paused: false,
            cwd: None,
            settled: false,
        });

        app.dispatch(finished_agent_event(
            old_session,
            uuid::Uuid::from_u128(15101),
        ));
        app.dispatch(Action::SessionBound(new_session));
        let new_binding_generation = app.session_binding_generation;
        app.dispatch(finished_agent_event(
            old_session,
            uuid::Uuid::from_u128(15101),
        ));
        app.dispatch(Action::NewSessionSyncFinished {
            generation: 1,
            session_id: old_session,
            binding_generation: 21,
            result: Ok(sync_success(old_session, "old", 15102)),
        });

        assert_eq!(app.session_id, Some(new_session));
        assert_eq!(app.session_binding_generation, new_binding_generation);
        assert!(app.pending_new_session.is_none());
        assert!(
            !app.chat.is_busy(),
            "the settled intent releases the chat latch"
        );
    }

    #[test]
    fn pending_new_session_rejects_a_different_binding_until_settlement() {
        let mut app = offline_app();
        let old_session = AgentSessionId(uuid::Uuid::from_u128(153));
        let other_session = AgentSessionId(uuid::Uuid::from_u128(154));
        app.session_id = Some(old_session);
        app.session_binding_generation = 23;
        app.chat.adopt_active_turn();
        app.pending_new_session = Some(PendingNewSession {
            generation: 2,
            session_id: Some(old_session),
            binding_generation: 23,
            request_id: None,
            cancel_attempts: 3,
            cancel_in_flight: false,
            sync_in_flight: false,
            sync_retry_count: 0,
            reconciliation_paused: false,
            cwd: None,
            settled: false,
        });

        app.dispatch(Action::SessionBound(other_session));

        assert_eq!(app.session_id, Some(old_session));
        assert_eq!(app.session_binding_generation, 23);
        assert!(app.pending_new_session.is_some());
        assert!(
            app.chat.is_busy(),
            "the active turn remains attached to its session"
        );
    }

    #[test]
    fn pending_new_session_rejects_resume_until_old_turn_settles() {
        let mut app = offline_app();
        let old_session = AgentSessionId(uuid::Uuid::from_u128(155));
        let resume_session = AgentSessionId(uuid::Uuid::from_u128(156));
        app.session_id = Some(old_session);
        app.session_binding_generation = 24;
        app.chat.adopt_active_turn();
        app.pending_new_session = Some(PendingNewSession {
            generation: 3,
            session_id: Some(old_session),
            binding_generation: 24,
            request_id: None,
            cancel_attempts: 3,
            cancel_in_flight: false,
            sync_in_flight: false,
            sync_retry_count: 0,
            reconciliation_paused: false,
            cwd: None,
            settled: false,
        });

        let cwd = PathBuf::from(app.workspace_root.clone());
        app.dispatch(Action::ResumeSession {
            id: resume_session,
            cwd,
        });

        assert_eq!(app.session_id, Some(old_session));
        assert_eq!(app.session_binding_generation, 24);
        assert!(app.pending_new_session.is_some());
        assert!(app.chat.is_busy());
    }

    #[tokio::test]
    async fn cancel_ack_is_not_settlement_but_idle_fenced_sync_is() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(15));
        let request_id = uuid::Uuid::from_u128(1501);
        app.session_id = Some(session_id);
        app.session_binding_generation = 11;
        app.active_request_id = Some(request_id);
        app.chat.adopt_active_turn();

        app.dispatch(Action::RequestNewSession { cwd: None });
        let generation = app.pending_new_session.as_ref().unwrap().generation;
        app.dispatch(Action::NewSessionCancelFinished {
            generation,
            session_id,
            binding_generation: 11,
            request_id,
            result: Ok("cancel accepted".into()),
        });
        assert_eq!(
            app.session_id,
            Some(session_id),
            "cancel ACK is not terminal proof"
        );
        assert!(app.pending_new_session.as_ref().unwrap().sync_in_flight);

        app.dispatch(Action::NewSessionSyncFinished {
            generation,
            session_id,
            binding_generation: 11,
            result: Ok(sync_success(session_id, "settled", 1502)),
        });
        assert_eq!(
            app.session_id, None,
            "idle fenced sync proves safe unbinding"
        );
        assert!(app.pending_new_session.is_none());
    }

    fn resumable_session(index: u128, title: &str) -> crate::shell::sessions::Session {
        let root = std::env::temp_dir().join(format!("ocean-resume-{index}"));
        crate::shell::sessions::Session {
            id: uuid::Uuid::from_u128(index + 1).to_string(),
            title: title.into(),
            cwd: root,
            worktree: "main".into(),
            branch: Some("main".into()),
            client_type: None,
            user_messages: 2,
            updated_ms: index as u64,
        }
    }

    #[test]
    fn image_view_resize_clears_static_geometry_for_immediate_replace() {
        let mut app = offline_app();
        app.image_view = Some(PathBuf::from("preview.png"));
        app.image_placed = true;

        app.on_crossterm(CrosstermEvent::Resize(120, 40));

        assert!(app.image_view.is_some(), "resize keeps viewer open");
        assert!(
            !app.image_placed,
            "next immediate draw must place new geometry"
        );
    }

    #[test]
    fn only_the_painted_center_contributes_image_placements() {
        let chat = vec![kitty::Placement {
            path: PathBuf::from("chat.png"),
            rect: Rect::new(1, 1, 10, 10),
        }];
        let editor = vec![kitty::Placement {
            path: PathBuf::from("editor.png"),
            rect: Rect::new(2, 2, 10, 10),
        }];
        let area = Rect::new(0, 0, 80, 24);

        assert_eq!(
            visible_image_placements(Center::Chat, area, &chat, &editor),
            chat
        );
        assert_eq!(
            visible_image_placements(Center::Editor, area, &chat, &editor),
            editor
        );
        assert!(visible_image_placements(Center::Graph, area, &chat, &editor).is_empty());
        assert!(visible_image_placements(Center::WorkflowGraph, area, &chat, &editor).is_empty());
        assert!(visible_image_placements(Center::Chat, Rect::default(), &chat, &editor).is_empty());
    }

    #[test]
    fn normal_startup_is_clean_chat_behind_launch_chooser() {
        let app = launch_app();
        assert!(app.launch_open, "normal startup presents the chooser");
        assert!(app.center == Center::Chat && app.focus == Focus::Center);
        assert!(!app.show_sessions && !app.show_tree && !app.show_term);
        assert!(
            app.session_id.is_none(),
            "normal startup never auto-resumes"
        );
    }

    #[tokio::test]
    async fn explicit_session_bypasses_chooser_without_replacing_launch_root() {
        let mut app = launch_app();
        let launch_root = app.workspace_root.clone();
        let session = resumable_session(7, "explicit session");
        let want = AgentSessionId(uuid::Uuid::parse_str(&session.id).unwrap());

        app.resume_initial_session(session)
            .expect("explicit resume");

        assert!(!app.launch_open);
        assert_eq!(app.workspace_root, launch_root);
        assert_eq!(app.session_id, Some(want));
        assert_eq!(
            app.session_activity_probe_generation, 1,
            "explicit --session resume must probe daemon-owned activity"
        );

        let turn_id = ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(77));
        let call_id = ocean_agent_sdk::ToolCallId(uuid::Uuid::from_u128(78));
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            session_id: want,
            turn_id,
            model: None,
        })));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallStarted {
                session_id: want,
                turn_id,
                call: ocean_agent_sdk::ToolCall {
                    id: call_id.clone(),
                    name: "todo".into(),
                    args_json: serde_json::json!({"action": "add", "text": "resumed"}),
                },
                started_at_ms: None,
            },
        )));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallFinished {
                session_id: want,
                turn_id,
                call_id,
                result: ocean_agent_sdk::ToolResult {
                    ok: true,
                    output: String::new(),
                    metadata_json: None,
                },
            },
        )));
        assert!(app.tray.is_visible(), "explicit session binds the tray");
    }

    #[tokio::test]
    async fn resume_initial_session_reports_resume_action_to_herdr() {
        let mut app = launch_app();
        let session = resumable_session(42, "herdr-resume-test");
        let want_str = session.id.clone();

        app.resume_initial_session(session)
            .expect("explicit resume");

        // The `--session` path must report `resume` (not `startup/new`)
        // so Herdr can distinguish a CLI restart from a new mint.
        assert_eq!(
            app.herdr.reported_session().map(|s| s.to_string()),
            Some(want_str),
        );
        assert!(app.herdr.is_ever_bound());
    }

    #[test]
    fn startup_notice_keeps_launch_chooser_open_and_unbound() {
        let mut app = launch_app();
        let notice = "no previous interactive session found";

        app.set_notice(notice.into());

        assert!(app.launch_open);
        assert!(app.session_id.is_none());
        assert_eq!(app.status_data().error, Some(notice));
    }

    #[tokio::test]
    async fn osc_7577_tracks_resume_bind_cd_new_and_clean_quit() {
        use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
        use std::sync::{Arc, Mutex};

        let token = "dummy-token-replace-me";
        let sent: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_buf = Arc::clone(&sent);

        let dir_a = std::env::temp_dir().join(format!("ocean-osc7577-a-{}", uuid::Uuid::new_v4()));
        let dir_b = std::env::temp_dir().join(format!("ocean-osc7577-b-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let dir_a_canon = std::fs::canonicalize(&dir_a).unwrap();
        let dir_b_canon = std::fs::canonicalize(&dir_b).unwrap();
        let dir_a_str = dir_a_canon.to_string_lossy().into_owned();
        let dir_b_str = dir_b_canon.to_string_lossy().into_owned();

        let client = DaemonClient::new("http://127.0.0.1:4780").unwrap();
        let mut app = App::new(client, dir_a_str.clone());
        app.resume = ResumeReporter::with_token_and_sink(
            token,
            std::process::id(),
            "http://127.0.0.1:4780",
            move |seq| sink_buf.lock().unwrap().push(seq.to_string()),
        );

        let session = resumable_session(77, "osc7577-resume-test");
        let session_id = AgentSessionId(uuid::Uuid::parse_str(&session.id).unwrap());

        app.resume_initial_session(session).expect("resume");
        assert_eq!(
            app.resume.reported_state(),
            Some((Some(session_id), dir_a_str.as_str()))
        );

        // `/cd` updates cwd while preserving the active `--session`.
        app.dispatch(Action::SwitchProject(dir_b_str.clone()));
        assert_eq!(
            app.resume.reported_state(),
            Some((Some(session_id), dir_b_str.as_str()))
        );

        // `/new` drops `--session` so a restart opens fresh `ocean` in the new dir.
        app.dispatch(Action::NewSession);
        assert_eq!(
            app.resume.reported_state(),
            Some((None, dir_b_str.as_str()))
        );

        // Binding a fresh session reports `--session <new_id>` in the new dir.
        let fresh_id = AgentSessionId(uuid::Uuid::new_v4());
        app.dispatch(Action::SessionBound(fresh_id));
        assert_eq!(
            app.resume.reported_state(),
            Some((Some(fresh_id), dir_b_str.as_str()))
        );

        // Clean `/quit` clears the resume record once.
        app.dispatch(Action::Quit);
        assert!(app.resume.is_cleared());

        let frames = sent.lock().unwrap();
        assert_eq!(frames.len(), 5, "expected 4 reports + 1 clear: {frames:?}");
        let decode_field = |frame: &str, key: &str| -> Option<String> {
            let body = frame.strip_prefix("\x1b]7577;")?.strip_suffix("\x1b\\")?;
            let (before_mac, _) = body.rsplit_once(":mac=")?;
            before_mac.split(':').find_map(|pair| {
                let (k, v) = pair.split_once('=')?;
                (k == key).then(|| v.to_string())
            })
        };
        let decode_b64 = |raw: &str| -> String {
            String::from_utf8(BASE64_STANDARD.decode(raw).unwrap()).unwrap()
        };

        let argv0: Vec<String> = decode_field(&frames[0], "argv")
            .unwrap()
            .split(',')
            .map(decode_b64)
            .collect();
        assert_eq!(argv0, vec!["ocean", "--session", &session_id.0.to_string()]);
        assert_eq!(
            decode_b64(&decode_field(&frames[0], "cwd").unwrap()),
            dir_a_str
        );

        let argv1: Vec<String> = decode_field(&frames[1], "argv")
            .unwrap()
            .split(',')
            .map(decode_b64)
            .collect();
        assert_eq!(argv1, vec!["ocean", "--session", &session_id.0.to_string()]);
        assert_eq!(
            decode_b64(&decode_field(&frames[1], "cwd").unwrap()),
            dir_b_str
        );

        let argv2: Vec<String> = decode_field(&frames[2], "argv")
            .unwrap()
            .split(',')
            .map(decode_b64)
            .collect();
        assert_eq!(argv2, vec!["ocean"]);
        assert_eq!(
            decode_b64(&decode_field(&frames[2], "cwd").unwrap()),
            dir_b_str
        );

        let argv3: Vec<String> = decode_field(&frames[3], "argv")
            .unwrap()
            .split(',')
            .map(decode_b64)
            .collect();
        assert_eq!(argv3, vec!["ocean", "--session", &fresh_id.0.to_string()]);
        assert_eq!(
            decode_b64(&decode_field(&frames[3], "cwd").unwrap()),
            dir_b_str
        );

        assert_eq!(decode_field(&frames[4], "clear").as_deref(), Some("1"));
        assert!(decode_field(&frames[4], "argv").is_none());

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[tokio::test]
    async fn whoever_types_on_the_start_card_writes_a_message() {
        let mut typed = launch_app();
        for ch in "just /go".chars() {
            typed.on_crossterm(key_event(KeyCode::Char(ch)));
        }
        assert!(!typed.launch_open);
        assert_eq!(typed.chat.composer_text(), "just /go");

        let mut pasted = launch_app();
        pasted.on_crossterm(CrosstermEvent::Paste("a pasted line".into()));
        assert!(!pasted.launch_open);
        assert_eq!(pasted.chat.composer_text(), "a pasted line");

        let mut chosen = launch_app();
        chosen.on_crossterm(key_event(KeyCode::Down));
        chosen.on_crossterm(key_event(KeyCode::Char(' ')));
        assert!(chosen.resume_open, "a space opens the chosen line");
        assert_eq!(chosen.chat.composer_text(), "");

        let mut left = launch_app();
        left.on_crossterm(CrosstermEvent::Key(key_with_modifiers(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL,
        )));
        assert!(left.should_quit);
    }

    #[test]
    fn launch_keyboard_routes_editor_graph_and_new_session() {
        let mut editor = launch_app();
        editor.launch_sel = 2;
        editor.launch_key(crossterm::event::KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ));
        assert!(!editor.launch_open && editor.center == Center::Editor);
        assert!(editor.show_tree, "editor route reveals files");

        let mut graph = launch_app();
        graph.launch_sel = 3;
        graph.launch_key(crossterm::event::KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ));
        assert!(!graph.launch_open && graph.center == Center::Graph);

        let mut fresh = launch_app();
        fresh.session_id = Some(AgentSessionId(uuid::Uuid::new_v4()));
        fresh.launch_sel = 0;
        fresh.launch_key(crossterm::event::KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ));
        assert!(!fresh.launch_open && fresh.session_id.is_none());
        assert!(fresh.center == Center::Chat);
    }

    #[test]
    fn launch_mouse_click_routes_and_short_window_keeps_selection_visible() {
        let mut app = launch_app();
        app.launch_sel = 3;
        let narrow = render_app_to_string(&mut app, 40, 8);
        assert!(
            narrow.contains("open graph"),
            "selected final row remains visible in a short terminal: {narrow:?}"
        );
        assert!(app.launch_hit.iter().any(|(_, index)| *index == 3));

        let mut app = launch_app();
        render_app_to_string(&mut app, 80, 20);
        let editor = app
            .launch_hit
            .iter()
            .find(|(_, index)| *index == 2)
            .expect("editor hit row")
            .0;
        app.on_crossterm(mouse(
            MouseEventKind::Down(MouseButton::Left),
            editor.x + 1,
            editor.y,
        ));
        assert!(!app.launch_open && app.center == Center::Editor);
        assert!(app.show_tree);
    }

    #[test]
    fn resume_window_tracks_selection_and_sanitizes_terminal_text() {
        let mut app = launch_app();
        app.resume_open = true;
        app.resume_sessions = (0..20)
            .map(|index| {
                let title = if index == 19 {
                    "selected\t\u{1b}row"
                } else {
                    "ordinary"
                };
                resumable_session(index, title)
            })
            .collect();
        app.resume_sel = 19;

        let screen = render_app_to_string(&mut app, 40, 8);
        assert!(screen.contains("selected"), "selected tail row is visible");
        assert!(!screen.contains('\t') && !screen.contains('\u{1b}'));
        assert!(app.resume_hit.iter().any(|(_, index)| *index == 19));

        app.resume_mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.resume_sel, 18);
        app.resume_mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.resume_sel, 19);
    }

    #[tokio::test]
    async fn resume_mouse_click_applies_visible_row() {
        let mut app = launch_app();
        app.resume_open = true;
        app.resume_sessions = vec![
            resumable_session(1, "first"),
            resumable_session(2, "second"),
        ];
        render_app_to_string(&mut app, 80, 20);
        let second = app
            .resume_hit
            .iter()
            .find(|(_, index)| *index == 1)
            .expect("second resume hit row")
            .0;
        let want = AgentSessionId(uuid::Uuid::parse_str(&app.resume_sessions[1].id).unwrap());

        app.on_crossterm(mouse(
            MouseEventKind::Down(MouseButton::Left),
            second.x + 1,
            second.y,
        ));

        assert!(!app.resume_open && !app.launch_open);
        assert_eq!(app.session_id, Some(want));
    }

    #[tokio::test]
    async fn resume_discovery_returns_through_action_channel() {
        let mut app = launch_app();
        while app.actions_rx.try_recv().is_ok() {}
        app.launch_sel = 1;
        app.launch_apply();
        assert!(app.resume_open && app.resume_loading);

        // No daemon answers this client, so discovery reads the operator's real
        // session files. The assertion is about the action-channel
        // plumbing — discovery RETURNS through the channel — not its latency,
        // so the bound is generous to stay honest on large archives and busy
        // machines.
        let action = tokio::time::timeout(Duration::from_secs(60), app.actions_rx.recv())
            .await
            .expect("bounded discovery")
            .expect("discovery action");
        assert!(matches!(
            &action,
            Action::ResumeSessionsLoaded {
                include_all: false,
                workspace_root,
                ..
            } if workspace_root == &app.workspace_root
        ));
        app.dispatch(action);
        assert!(!app.resume_loading);
    }

    #[test]
    fn resume_title_shows_hidden_counts_and_show_all_rows_carry_kind_tags() {
        let mut app = launch_app();
        app.launch_open = false;
        app.resume_open = true;
        // Fixed cwd: the host temp dir may itself sit under `factory/worktrees`.
        let mut plain_chat = resumable_session(1, "plain chat");
        plain_chat.cwd = PathBuf::from("/home/u/proj");
        let hidden = crate::shell::sessions::HiddenCounts {
            foreman: 13,
            factory: 2187,
            headless: 0,
        };
        app.dispatch(Action::ResumeSessionsLoaded {
            workspace_root: app.workspace_root.clone(),
            include_all: false,
            title_epoch: 0,
            fell_back_global: false,
            hidden,
            sessions: vec![plain_chat.clone()],
        });
        let default_view = render_app_to_string(&mut app, 120, 24);
        assert!(
            default_view.contains("13 foreman threads, 2,187 factory runs hidden"),
            "{default_view}"
        );
        assert!(!default_view.contains("[chat]"), "{default_view}");

        app.resume_show_all = true;
        let mut worker = resumable_session(2, "worker run");
        worker.client_type = Some("factory".into());
        worker.cwd = PathBuf::from("/x/factory/worktrees/acme/app");
        app.dispatch(Action::ResumeSessionsLoaded {
            workspace_root: app.workspace_root.clone(),
            include_all: true,
            title_epoch: 0,
            fell_back_global: false,
            hidden: Default::default(),
            sessions: vec![worker, plain_chat],
        });
        assert_eq!(app.resume_sessions[0].title, "plain chat");
        assert_eq!(app.resume_sessions[1].title, "worker run");
        let all_view = render_app_to_string(&mut app, 120, 24);
        assert!(!all_view.contains("hidden"), "{all_view}");
        assert!(all_view.contains("[chat]"), "{all_view}");
        assert!(all_view.contains("[factory acme/app]"), "{all_view}");
    }

    #[test]
    fn resume_rows_show_title_age_and_short_cwd_sanitized() {
        let mut app = launch_app();
        app.launch_open = false;
        app.resume_open = true;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let mut session = resumable_session(4, "alpha\t\u{1b}beta");
        session.cwd = App::home_dir().join("ocean-resume-row\t\u{1b}name");
        session.updated_ms = now;
        app.resume_sessions = vec![session];

        let screen = render_app_to_string(&mut app, 96, 24);
        let row = screen
            .lines()
            .find(|line| line.contains("alpha"))
            .expect("title stays visible");
        let title_at = row.find("alpha").unwrap();
        let cwd_at = row.find("ocean-resume-row").expect("short cwd");
        let age_at = row.rfind("now").expect("relative age");
        assert!(title_at < cwd_at && cwd_at < age_at, "{row}");
        assert!(row.contains("beta"), "{row}");
        assert!(row.contains("name"), "{row}");
        assert!(!screen.contains('\t') && !screen.contains('\u{1b}'));
        assert!(screen.contains("^a all"), "{screen}");
    }

    #[tokio::test]
    async fn resume_ctrl_a_toggles_show_all_and_drops_stale_discovery() {
        let mut app = launch_app();
        app.launch_open = false;
        app.resume_open = true;
        let filtered = render_app_to_string(&mut app, 96, 24);
        assert!(filtered.contains("^a all"), "{filtered}");
        assert!(!filtered.contains("RESUME SESSION / all"), "{filtered}");

        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
        ));
        assert!(
            !app.resume_show_all,
            "plain a stays free for type-to-filter"
        );

        while app.actions_rx.try_recv().is_ok() {}
        app.resume_loading = true;
        app.resume_sel = 4;
        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::CONTROL,
        ));
        assert!(app.resume_show_all);
        assert_eq!(app.resume_sel, 0);
        assert!(app.resume_loading);

        app.dispatch(Action::ResumeSessionsLoaded {
            workspace_root: app.workspace_root.clone(),
            include_all: false,
            title_epoch: 0,
            fell_back_global: false,
            hidden: Default::default(),
            sessions: vec![resumable_session(7, "stale-hidden")],
        });
        app.dispatch(Action::ResumeSessionsLoaded {
            workspace_root: "not-the-open-workspace".into(),
            include_all: true,
            title_epoch: 0,
            fell_back_global: true,
            hidden: Default::default(),
            sessions: vec![resumable_session(8, "wrong-root")],
        });
        assert!(
            app.resume_sessions
                .iter()
                .all(|session| session.title != "stale-hidden" && session.title != "wrong-root"),
            "stale include_all and workspace results must be ignored"
        );
        assert!(app.resume_loading);
        assert!(!app.resume_fallback_global);

        let action = tokio::time::timeout(Duration::from_secs(60), app.actions_rx.recv())
            .await
            .expect("show-all toggle requests discovery while a load is in flight")
            .expect("discovery action");
        assert!(matches!(
            &action,
            Action::ResumeSessionsLoaded {
                include_all: true,
                workspace_root,
                ..
            } if workspace_root == &app.workspace_root
        ));

        app.dispatch(Action::ResumeSessionsLoaded {
            workspace_root: app.workspace_root.clone(),
            include_all: true,
            title_epoch: 0,
            fell_back_global: false,
            hidden: Default::default(),
            sessions: vec![resumable_session(9, "shown-all")],
        });
        assert_eq!(app.resume_sessions[0].title, "shown-all");
        assert!(!app.resume_loading);

        let showing_all = render_app_to_string(&mut app, 96, 24);
        assert!(showing_all.contains("^a interactive"), "{showing_all}");
        assert!(
            showing_all.contains("RESUME SESSION / all"),
            "{showing_all}"
        );
        assert!(showing_all.contains("shown-all"), "{showing_all}");

        app.resume_loading = true;
        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::CONTROL,
        ));
        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::NONE,
        ));
        assert!(app.resume_show_all);
        assert_eq!(app.resume_sessions[0].title, "shown-all");
    }

    #[test]
    fn resume_global_fallback_lists_sessions_without_workspace_empty_notice() {
        let mut app = launch_app();
        app.launch_open = false;
        app.resume_open = true;
        app.resume_show_all = false;
        app.resume_loading = true;
        app.dispatch(Action::ResumeSessionsLoaded {
            workspace_root: app.workspace_root.clone(),
            include_all: false,
            title_epoch: 0,
            fell_back_global: true,
            hidden: Default::default(),
            sessions: vec![resumable_session(5, "from-elsewhere")],
        });
        assert!(app.resume_fallback_global);
        assert!(!app.resume_loading);

        let screen = render_app_to_string(&mut app, 96, 24);
        assert!(screen.contains("from-elsewhere"), "{screen}");
        assert!(screen.contains("RESUME SESSION / recent"), "{screen}");
        assert!(!screen.contains("in this workspace"), "{screen}");

        app.resume_sessions.clear();
        let empty = render_app_to_string(&mut app, 96, 24);
        assert!(empty.contains("no resumable Ocean sessions"), "{empty}");
        assert!(!empty.contains("in this workspace"), "{empty}");
    }

    fn resume_type(app: &mut App, text: &str) {
        for c in text.chars() {
            app.resume_key(crossterm::event::KeyEvent::new(
                KeyCode::Char(c),
                KeyModifiers::NONE,
            ));
        }
    }

    fn filter_resume_session(id: &str, title: &str, cwd: &str) -> crate::shell::sessions::Session {
        let mut session = resumable_session(1, title);
        session.id = id.to_string();
        session.cwd = PathBuf::from(cwd);
        session
    }

    fn filtered_titles(app: &App) -> Vec<String> {
        app.resume_filtered()
            .iter()
            .map(|session| session.title.clone())
            .collect()
    }

    #[tokio::test]
    async fn open_resume_action_opens_the_picker() {
        let mut app = offline_app();
        app.resume_query = "stale".into();
        app.resume_show_all = true;
        app.dispatch(Action::OpenResume);
        assert!(app.resume_open);
        assert!(app.resume_query.is_empty());
        assert!(!app.resume_show_all);
        assert_eq!(app.resume_sel, 0);
    }

    #[tokio::test]
    async fn resume_type_to_filter_narrows_rows_and_resumes_the_match() {
        let mut app = offline_app();
        app.resume_open = true;
        let alpha = filter_resume_session(
            "11111111-1111-4111-8111-111111111111",
            "alpha notes",
            "/tmp/alpha-cwd",
        );
        let beta_id = "22222222-2222-4222-8222-222222222222";
        let beta = filter_resume_session(beta_id, "other work", "/tmp/src/cwd-filter");
        let gamma = filter_resume_session(
            "33333333-3333-4333-8333-333333333333",
            "gamma plan",
            "/tmp/gamma-cwd",
        );
        app.resume_sel = 9;
        app.resume_query = "alpha".into();
        app.dispatch(Action::ResumeSessionsLoaded {
            workspace_root: app.workspace_root.clone(),
            include_all: false,
            title_epoch: 0,
            fell_back_global: false,
            hidden: Default::default(),
            sessions: vec![alpha.clone(), beta.clone(), gamma.clone()],
        });
        assert_eq!(app.resume_sel, 0, "selection clamps to the filtered list");
        assert_eq!(filtered_titles(&app), vec!["alpha notes".to_string()]);

        app.resume_query.clear();
        resume_type(&mut app, "a");
        assert!(
            !app.resume_show_all,
            "plain a filters and does not toggle show-all"
        );
        assert_eq!(app.resume_query, "a");
        assert_eq!(
            filtered_titles(&app),
            vec!["alpha notes".to_string(), "gamma plan".to_string()]
        );
        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        ));
        assert_eq!(app.resume_sel, 1);
        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        ));
        assert_eq!(app.resume_sel, 1, "down stops on the last filtered row");
        app.resume_mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.resume_sel, 0);

        resume_type(&mut app, "lpha");
        assert_eq!(app.resume_query, "alpha");
        assert_eq!(filtered_titles(&app), vec!["alpha notes".to_string()]);
        for _ in 0..4 {
            app.resume_key(crossterm::event::KeyEvent::new(
                KeyCode::Backspace,
                KeyModifiers::NONE,
            ));
        }
        assert_eq!(app.resume_query, "a");
        assert_eq!(
            filtered_titles(&app),
            vec!["alpha notes".to_string(), "gamma plan".to_string()],
            "backspace widens the filtered rows"
        );

        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        ));
        assert!(app.resume_query.is_empty());
        assert!(app.resume_open, "esc clears a query before closing");
        assert_eq!(filtered_titles(&app).len(), 3);

        resume_type(&mut app, "cwd-filter");
        assert_eq!(filtered_titles(&app), vec!["other work".to_string()]);
        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        ));
        resume_type(&mut app, "2222");
        assert_eq!(
            filtered_titles(&app),
            vec!["other work".to_string()],
            "id prefix matches, a mid-id fragment would not"
        );

        let query_before = app.resume_query.clone();
        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::CONTROL,
        ));
        assert_eq!(
            app.resume_query, query_before,
            "ctrl+r refreshes, it does not type"
        );
        assert!(app.resume_loading);
        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::CONTROL,
        ));
        assert!(app.resume_show_all);
        assert_eq!(app.resume_query, query_before);
        assert_eq!(app.resume_sel, 0);

        app.resume_query = "zzzz-nope".into();
        let none = render_app_to_string(&mut app, 96, 24);
        assert!(none.contains("no matching sessions"), "{none}");
        assert!(none.contains("zzzz-nope"), "{none}");
        assert!(app.resume_hit.is_empty());

        app.resume_show_all = false;
        app.resume_query = "cwd-filter".into();
        app.resume_sel = 0;
        let screen = render_app_to_string(&mut app, 96, 24);
        assert!(screen.contains("other work"), "{screen}");
        assert!(!screen.contains("alpha notes"), "{screen}");
        let row = app
            .resume_hit
            .iter()
            .find(|(_, index)| *index == 0)
            .expect("filtered row")
            .0;
        let want = AgentSessionId(uuid::Uuid::parse_str(beta_id).unwrap());
        app.on_crossterm(mouse(
            MouseEventKind::Down(MouseButton::Left),
            row.x + 1,
            row.y,
        ));
        assert!(!app.resume_open);
        assert_eq!(app.session_id, Some(want));

        app.resume_open = true;
        app.resume_sessions = vec![alpha, beta, gamma];
        app.resume_query = "2222".into();
        app.resume_sel = 0;
        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        ));
        assert!(!app.resume_open);
        assert_eq!(app.session_id, Some(want));

        app.resume_open = true;
        app.resume_query.clear();
        app.on_crossterm(CrosstermEvent::Paste("/mod\n".into()));
        assert!(
            !app.chat.wants_tab(),
            "paste must not leak into the composer"
        );
        assert_eq!(app.resume_query, "/mod");
        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        ));
        assert!(app.resume_query.is_empty() && app.resume_open);
        app.resume_key(crossterm::event::KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        ));
        assert!(!app.resume_open);
    }

    #[test]
    fn chooser_helpers_scroll_and_clamp_by_terminal_cells() {
        assert_eq!(selection_window_start(0, 20, 5), 0);
        assert_eq!(selection_window_start(4, 20, 5), 0);
        assert_eq!(selection_window_start(19, 20, 5), 15);
        assert_eq!(selection_window_start(3, 4, 5), 0);
        let clean = truncate_cells("ab\t界\u{1b}tail", 8);
        assert!(!clean.contains('\t') && !clean.contains('\u{1b}'));
        assert!(UnicodeWidthStr::width(clean.as_str()) <= 8);
    }

    // ── bracketed paste routing ─────────────────────────────────────────────

    #[test]
    fn paste_routes_to_the_focused_chat_composer() {
        let mut app = offline_app();
        app.on_crossterm(CrosstermEvent::Paste("/mod".into()));
        assert!(
            app.chat.wants_tab(),
            "pasted text must reach the composer (slash palette open)"
        );
    }

    #[test]
    fn open_overlay_swallows_paste_instead_of_leaking_to_composer() {
        let mut app = offline_app();
        app.settings_open = true;
        app.on_crossterm(CrosstermEvent::Paste("/mod".into()));
        assert!(
            !app.chat.wants_tab(),
            "paste must not leak beneath a modal overlay"
        );
    }

    #[test]
    fn permissions_overlay_renders_all_modes_and_tracks_effective_policy() {
        let mut app = offline_app();
        app.permissions_open = true;
        app.accept_permission_settings(&PermissionSettingsResponse {
            ok: true,
            error: None,
            persisted: Some(PermissionMode::Automatic),
            effective: PermissionMode::Automatic,
            env_override: None,
        });

        let screen = render_app_to_string(&mut app, 90, 24);
        assert!(screen.contains("PERMISSIONS"));
        assert!(screen.contains("Manually approve"));
        assert!(screen.contains("Automatically approve"));
        assert!(screen.contains("Skip all approvals"));
        assert!(screen.contains("approve each action"));
        assert!(screen.contains("anything looks unsafe"));
        assert!(screen.contains("Even unsafe actions run"));
        assert!(screen.contains("calls that need a person pause"));
        assert!(screen.contains("current"));
        assert_eq!(app.permissions_hit.len(), 3);
    }

    #[test]
    fn permission_picker_navigation_and_env_override_feedback_are_truthful() {
        let mut app = offline_app();
        let session = AgentSessionId::new_v4();
        app.session_id = Some(session);
        app.permissions_open = true;
        app.permissions_sel = permission_mode_index(PermissionMode::Automatic);
        app.permissions_key(crossterm::event::KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::NONE,
        ));
        assert_eq!(
            PERMISSION_OPTIONS[app.permissions_sel].0,
            PermissionMode::SkipAll
        );
        let pending = PermissionId::new_v4();
        let request_id = RequestId::new_v4();
        app.pending_permissions.insert(
            pending,
            PendingPermission {
                request_id,
                person_required: false,
            },
        );
        while app.actions_rx.try_recv().is_ok() {}
        app.dispatch(Action::PermissionModeSaved(Ok(
            PermissionSettingsResponse {
                ok: true,
                error: None,
                persisted: Some(PermissionMode::Manual),
                effective: PermissionMode::SkipAll,
                env_override: Some(PermissionMode::SkipAll),
            },
        )));
        assert!(!app.permissions_open);
        assert!(app.status.contains("OCEAN_YOLO"));
        assert!(app.status.contains("Skip all approvals"));
        assert!(matches!(
            app.actions_rx.try_recv(),
            Ok(Action::PermissionDecided {
                permission_id,
                decision: PermissionDecision::Allow,
                by_person: false,
            }) if permission_id == pending
        ));
        assert!(app.skip_all_requests.contains(&request_id));

        let mut finished = ocean_core::EventEnvelope::new(ocean_core::OceanEvent::TurnFinished {
            ok: true,
            wall_ms: 1,
        });
        finished.request_id = Some(request_id);
        app.dispatch(Action::OceanEvent(Box::new(finished)));
        assert!(!app.skip_all_requests.contains(&request_id));

        // The cached global display may still say skip-all, but a NEW request
        // was not active when the save was confirmed and must never auto-allow.
        let next_request = RequestId::new_v4();
        let next_permission = PermissionId::new_v4();
        let mut request =
            ocean_core::EventEnvelope::new(ocean_core::OceanEvent::PermissionRequest {
                tool: "write".into(),
                reason: "permission required".into(),
                args: serde_json::json!({}),
                person_required: false,
                can_always_allow: false,
            });
        request.request_id = Some(next_request);
        request.permission_id = Some(next_permission);
        request.session_id = Some(session.0);
        while app.actions_rx.try_recv().is_ok() {}
        app.dispatch(Action::OceanEvent(Box::new(request)));
        assert!(app.pending_permissions.contains_key(&next_permission));
        assert!(matches!(
            app.actions_rx.try_recv(),
            Err(TryRecvError::Empty)
        ));
    }

    #[test]
    fn global_permission_requests_require_a_matching_bound_session() {
        use ocean_core::{EventEnvelope, OceanEvent};

        let mut app = offline_app();
        let session = AgentSessionId::new_v4();
        app.pending_permission_submit = Some(PendingPermissionSubmit {
            token: "submit-token".into(),
            folder: String::new(),
            decisions: HashMap::new(),
        });
        let request = |event_session, request_id, permission_id| {
            let mut env = EventEnvelope::new(OceanEvent::PermissionRequest {
                tool: "session_tool".into(),
                reason: "approval required".into(),
                args: serde_json::json!({}),
                person_required: false,
                can_always_allow: false,
            });
            env.session_id = event_session;
            env.request_id = Some(request_id);
            env.permission_id = Some(permission_id);
            Action::OceanEvent(Box::new(env))
        };

        for (bound_session, event_session) in [
            (None, None),
            (None, Some(session.0)),
            (Some(session), None),
            (Some(session), Some(uuid::Uuid::new_v4())),
        ] {
            app.session_id = bound_session;
            app.dispatch(request(
                event_session,
                RequestId::new_v4(),
                PermissionId::new_v4(),
            ));
            assert!(app.pending_permissions.is_empty());
            assert!(!render_app_to_string(&mut app, 90, 24).contains("session_tool"));
        }
        for key in ['y', 'n'] {
            assert!(!matches!(
                app.chat.handle_key(crossterm::event::KeyEvent::new(
                    KeyCode::Char(key),
                    KeyModifiers::CONTROL,
                )),
                Some(Action::PermissionDecided { .. })
            ));
        }

        let request_id = RequestId::new_v4();
        let permission_id = PermissionId::new_v4();
        app.active_request_id = Some(request_id);
        app.dispatch(request(Some(session.0), request_id, permission_id));
        assert_eq!(app.decision_tokens[&request_id], "submit-token");
        assert!(render_app_to_string(&mut app, 90, 24).contains("session_tool"));

        app.dispatch(Action::PermissionModeSaved(Ok(
            PermissionSettingsResponse {
                ok: true,
                error: None,
                persisted: Some(PermissionMode::SkipAll),
                effective: PermissionMode::SkipAll,
                env_override: None,
            },
        )));
        assert!(matches!(
            app.actions_rx.try_recv(),
            Ok(Action::PermissionDecided {
                permission_id: id,
                decision: PermissionDecision::Allow,
                by_person: false,
            }) if id == permission_id
        ));
        assert!(matches!(
            app.actions_rx.try_recv(),
            Err(TryRecvError::Empty)
        ));
    }

    /// Skip-all reaches a waiting question in two ways: the save releases what
    /// already waits, and what the same turn asks later. Neither may answer one
    /// that needs a person, whether it came live or with a reconnect.
    #[test]
    fn skip_all_leaves_a_question_that_needs_a_person() {
        use ocean_core::{EventEnvelope, OceanEvent, PermissionStatus};

        for live in [true, false] {
            let mut app = offline_app();
            let session = AgentSessionId::new_v4();
            app.session_id = Some(session);
            let request_id = RequestId::new_v4();
            let ask = |app: &mut App, person_required| {
                let status = PermissionStatus {
                    permission_id: PermissionId::new_v4(),
                    request_id,
                    session_id: Some(session.0),
                    tool: "land_pr".into(),
                    reason: "permission required for land_pr".into(),
                    args: serde_json::json!({"number": 7}),
                    created_at: chrono::Utc::now(),
                    person_required,
                    can_always_allow: false,
                    room: None,
                };
                let id = status.permission_id;
                if live {
                    let mut env = EventEnvelope::new(OceanEvent::PermissionRequest {
                        tool: status.tool,
                        reason: status.reason,
                        args: status.args,
                        person_required,
                        can_always_allow: false,
                    });
                    env.session_id = status.session_id;
                    env.request_id = Some(request_id);
                    env.permission_id = Some(id);
                    app.dispatch(Action::OceanEvent(Box::new(env)));
                } else {
                    let mut waiting: Vec<_> = app
                        .pending_permissions
                        .iter()
                        .map(|(id, pending)| PermissionStatus {
                            permission_id: *id,
                            person_required: pending.person_required,
                            ..status.clone()
                        })
                        .collect();
                    waiting.push(status);
                    app.dispatch(Action::PendingPermissions(waiting));
                }
                id
            };
            let allowed = |app: &mut App| {
                let mut ids = Vec::new();
                while let Ok(action) = app.actions_rx.try_recv() {
                    if let Action::PermissionDecided {
                        permission_id,
                        decision,
                        by_person,
                    } = action
                    {
                        assert!(decision == PermissionDecision::Allow && !by_person);
                        ids.push(permission_id);
                    }
                }
                ids
            };

            let ordinary = ask(&mut app, false);
            let marked = ask(&mut app, true);
            assert!(allowed(&mut app).is_empty());
            app.dispatch(Action::PermissionModeSaved(Ok(
                PermissionSettingsResponse {
                    ok: true,
                    error: None,
                    persisted: Some(PermissionMode::SkipAll),
                    effective: PermissionMode::SkipAll,
                    env_override: None,
                },
            )));
            assert_eq!(allowed(&mut app), [ordinary], "live: {live}");

            let later = ask(&mut app, false);
            let later_marked = ask(&mut app, true);
            assert_eq!(allowed(&mut app), [later], "live: {live}");
            for id in [marked, later_marked] {
                assert!(app.pending_permissions[&id].person_required);
            }
        }
    }

    /// ⌃Y answers what the last frame showed, so a card behind a popup, or one
    /// a tiny window dropped, is not answered.
    #[test]
    fn an_approval_that_the_app_does_not_show_is_not_answered() {
        let mut app = offline_app();
        let session = AgentSessionId::new_v4();
        app.session_id = Some(session);
        let mut env = ocean_core::EventEnvelope::new(ocean_core::OceanEvent::PermissionRequest {
            tool: "land_pr".into(),
            reason: "permission required for land_pr".into(),
            args: serde_json::json!({"number": 7}),
            person_required: false,
            can_always_allow: false,
        });
        env.session_id = Some(session.0);
        env.request_id = Some(RequestId::new_v4());
        env.permission_id = Some(PermissionId::new_v4());
        app.dispatch(Action::OceanEvent(Box::new(env)));
        let ctrl_y = crossterm::event::KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);

        let allows = |app: &mut App| {
            app.chat.reading_time_passes();
            let action = app.chat.handle_key(ctrl_y);
            matches!(action, Some(Action::PermissionDecided { .. }))
        };
        assert!(render_app_to_string(&mut app, 90, 24).contains("number: 7"));
        assert!(allows(&mut app));

        app.permissions_open = true;
        render_app_to_string(&mut app, 90, 24);
        assert!(app.chat.handle_key(ctrl_y).is_none(), "behind a popup");
        app.permissions_open = false;

        app.center = Center::Graph;
        render_app_to_string(&mut app, 90, 24);
        assert!(app.chat.handle_key(ctrl_y).is_none(), "on another surface");
        app.center = Center::Chat;

        assert!(!render_app_to_string(&mut app, 39, 24).contains("number: 7"));
        assert!(app.chat.handle_key(ctrl_y).is_none(), "window too small");

        render_app_to_string(&mut app, 90, 24);
        assert!(allows(&mut app));
    }

    #[test]
    fn global_permission_snapshot_rebuilds_current_cards_and_preserves_decision_routing() {
        check_global_permission_decision_routing(false);
    }

    #[test]
    fn global_permission_decision_is_released_by_scoped_turn_start() {
        check_global_permission_decision_routing(true);
    }

    fn check_global_permission_decision_routing(started_first: bool) {
        use ocean_core::{EventEnvelope, OceanEvent, PermissionStatus};

        let mut app = offline_app();
        let session = AgentSessionId(uuid::Uuid::new_v4());
        app.session_id = Some(session);
        app.chat.seed_pending_submission_for_test(1);
        app.pending_permission_submit = Some(PendingPermissionSubmit {
            token: "submit-token".into(),
            folder: String::new(),
            decisions: HashMap::new(),
        });

        let permission = |session_id, tool: &str| PermissionStatus {
            permission_id: PermissionId::new_v4(),
            request_id: RequestId::new_v4(),
            session_id: Some(session_id),
            tool: tool.into(),
            reason: "approval required".into(),
            args: serde_json::json!({}),
            created_at: chrono::Utc::now(),
            person_required: false,
            can_always_allow: false,
            room: None,
        };
        let envelope = |permission: &PermissionStatus, event| {
            let mut env = EventEnvelope::new(event);
            env.session_id = permission.session_id;
            env.permission_id = Some(permission.permission_id);
            env.request_id = Some(permission.request_id);
            Action::OceanEvent(Box::new(env))
        };
        let request = |permission: &PermissionStatus| {
            envelope(
                permission,
                OceanEvent::PermissionRequest {
                    tool: permission.tool.clone(),
                    reason: permission.reason.clone(),
                    args: permission.args.clone(),
                    person_required: permission.person_required,
                    can_always_allow: false,
                },
            )
        };

        let stale = permission(session.0, "stale_tool");
        let foreign = permission(uuid::Uuid::new_v4(), "foreign_tool");
        let recovered = permission(session.0, "recovered_tool");
        let unrelated = permission(session.0, "unrelated_tool");
        let mut settled = permission(session.0, "settled_tool");
        settled.request_id = recovered.request_id;
        let decide = |permission: &PermissionStatus, allow| Action::PermissionDecided {
            permission_id: permission.permission_id,
            decision: if allow {
                PermissionDecision::Allow
            } else {
                PermissionDecision::Deny { reason: None }
            },
            by_person: true,
        };

        app.dispatch(request(&stale));
        app.dispatch(decide(&stale, true));
        app.dispatch(request(&foreign));
        assert!(!app.pending_permissions.contains_key(&foreign.permission_id));
        app.dispatch(Action::PendingPermissions(vec![
            recovered.clone(),
            unrelated.clone(),
            settled.clone(),
            foreign,
        ]));
        // A replay can repeat a card already installed by reconciliation.
        app.dispatch(request(&recovered));
        app.set_notice("read the call first".into());
        app.dispatch(decide(&recovered, started_first));
        assert!(app.status.is_empty());
        app.dispatch(decide(&unrelated, true));
        app.dispatch(decide(&settled, true));
        app.dispatch(envelope(
            &settled,
            OceanEvent::PermissionDecision {
                allowed: false,
                reason: None,
                device: None,
            },
        ));
        assert!(app.decision_tokens.is_empty());
        assert!(matches!(
            app.actions_rx.try_recv(),
            Err(TryRecvError::Empty)
        ));

        let turn_id = ocean_agent_sdk::AgentTurnId(recovered.request_id);
        if started_first {
            app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
                turn_id,
                session_id: session,
                model: Some("test-model".into()),
            })));
        } else {
            app.dispatch(Action::TurnAccepted {
                submission_id: 1,
                turn_id,
            });
        }
        let tracked = |permission: &PermissionStatus| {
            let pending = PendingPermission {
                request_id: permission.request_id,
                person_required: false,
            };
            (permission.permission_id, pending)
        };
        assert_eq!(
            app.pending_permissions,
            HashMap::from([tracked(&recovered), tracked(&unrelated)])
        );
        assert_eq!(app.decision_tokens[&recovered.request_id], "submit-token");
        assert!(!app.decision_tokens.contains_key(&unrelated.request_id));
        assert!(matches!(
            app.actions_rx.try_recv(),
            Ok(Action::PermissionDecided { permission_id, decision, by_person: true })
                if permission_id == recovered.permission_id
                    && (decision == PermissionDecision::Allow) == started_first
        ));
        assert!(matches!(
            app.actions_rx.try_recv(),
            Err(TryRecvError::Empty)
        ));

        let screen = render_app_to_string(&mut app, 90, 24);
        assert_eq!(screen.matches("recovered_tool").count(), 1);
        assert!(!screen.contains("stale_tool") && !screen.contains("foreign_tool"));

        // A cancellation in the replay can settle a gate without a decision frame.
        app.dispatch(envelope(&recovered, OceanEvent::Cancelled { reason: None }));
        assert_eq!(
            app.pending_permissions,
            HashMap::from([tracked(&unrelated)])
        );
        assert!(!render_app_to_string(&mut app, 90, 24).contains("recovered_tool"));
    }

    #[test]
    fn provider_key_entry_accepts_bracketed_paste() {
        let mut app = offline_app();
        app.providers_open = true;
        app.providers_mode = ProvidersMode::KeyEntry {
            block_key: "deepseek".into(),
            buffer: String::new(),
        };
        app.on_crossterm(CrosstermEvent::Paste("sk-live-123\n".into()));
        let ProvidersMode::KeyEntry { buffer, .. } = &app.providers_mode else {
            panic!("key-entry mode must survive a paste");
        };
        assert_eq!(buffer, "sk-live-123", "printable chars land, newline drops");
        assert!(app.providers_open, "popup stays open");
    }

    #[test]
    fn installed_update_notice_renders_once_without_interrupting_typing() {
        let mut app = offline_app();
        let notice = "Ocean 0.2.4 is installed. Restart Ocean to use it.";
        app.on_crossterm(key_event(KeyCode::Char('a')));
        app.dispatch(Action::InstalledUpdateNotice(Some(notice.into())));
        assert_eq!(
            render_app_to_string(&mut app, 90, 24)
                .matches(notice)
                .count(),
            1
        );
        app.on_crossterm(key_event(KeyCode::Char('b')));
        assert_eq!(app.chat.composer_text(), "ab");

        app.dispatch(Action::InstalledUpdateNotice(None));
        assert!(!render_app_to_string(&mut app, 90, 24).contains(notice));
    }

    #[test]
    fn bottom_bar_composes_buttons_plus_model_and_clicks_route() {
        for width in [40u16, 80, 120] {
            let mut app = offline_app();
            app.models_current = "claude-x".into();
            let screen = render_app_to_string(&mut app, width, 12);
            let status_row = screen.lines().last().expect("status row");
            assert!(
                status_row.contains("claude-x"),
                "model survives the composed bar at {width} cols: {status_row:?}"
            );
            assert_eq!(
                app.buttons.len(),
                6,
                "all six buttons hit-testable at {width} cols"
            );
            assert!(
                app.buttons
                    .iter()
                    .all(|(r, _)| r.y == 11 && r.x + r.width <= width),
                "button hit rects stay inside the bottom row at {width} cols"
            );
            // The user's acceptance criterion is the MOUSE: click the first
            // (sessions) and last (files) buttons at their rect centers and
            // prove the toggles fire through the real event path.
            let click = |app: &mut App, r: Rect| {
                for kind in [
                    MouseEventKind::Down(MouseButton::Left),
                    MouseEventKind::Up(MouseButton::Left),
                ] {
                    app.on_crossterm(CrosstermEvent::Mouse(crossterm::event::MouseEvent {
                        kind,
                        column: r.x + r.width / 2,
                        row: r.y,
                        modifiers: crossterm::event::KeyModifiers::NONE,
                    }));
                }
            };
            let first = app.buttons.first().expect("sessions button").0;
            let last = app.buttons.last().expect("files button").0;
            assert!(
                !app.show_sessions && !app.show_tree,
                "fresh app starts with both rails hidden"
            );
            click(&mut app, first);
            assert!(
                app.show_sessions,
                "clicking the sessions button shows the rail at {width} cols"
            );
            click(&mut app, last);
            assert!(
                app.show_tree,
                "clicking the files button shows the tree at {width} cols"
            );
        }
    }

    fn render_app_to_string(app: &mut App, width: u16, height: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).expect("test terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw app");
        let buf = terminal.backend().buffer();
        let area = buf.area;
        let mut out = String::new();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buf.cell((x, y)) {
                    out.push_str(cell.symbol());
                }
            }
            out.push('\n');
        }
        out
    }

    fn key_event(code: KeyCode) -> CrosstermEvent {
        CrosstermEvent::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn login_done_sets_status_and_clears_in_flight() {
        let mut app = offline_app();
        app.login_in_flight = true;
        app.status = "pending".into();

        app.dispatch(Action::LoginDone("claude login complete".into()));

        assert_eq!(app.status, "claude login complete");
        assert!(
            !app.login_in_flight,
            "LoginDone must clear the in-flight guard"
        );
    }

    #[test]
    fn login_while_in_flight_reports_busy_without_spawning() {
        let mut app = offline_app();
        app.login_in_flight = true;
        // Drain anything `App::new` may have queued before the assertion.
        while app.actions_rx.try_recv().is_ok() {}

        app.dispatch(Action::Login(LoginTarget::Claude(None)));

        assert_eq!(app.status, "login already in progress");
        assert!(
            app.login_in_flight,
            "guard must stay set while a login is in flight"
        );
        // The busy guard must NOT spawn the OAuth flow — nothing is emitted.
        assert!(matches!(
            app.actions_rx.try_recv(),
            Err(TryRecvError::Empty)
        ));
    }

    #[test]
    fn open_in_surface_without_a_session_sets_an_honest_notice() {
        // `/web` or `/desk` before any turn is bound must not open a surface
        // on an empty chat — it says why nothing opened.
        let mut app = offline_app();
        assert!(app.session_id.is_none());

        app.dispatch(Action::OpenInSurface(SurfaceTarget::Web));
        assert_eq!(app.status, "no session yet — send a message first");

        app.dispatch(Action::OpenInSurface(SurfaceTarget::Desktop));
        assert_eq!(app.status, "no session yet — send a message first");
    }

    /// A throwaway directory that exists on disk, for the `/cd` tests.
    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ocean-tui-cd-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        dir.canonicalize().expect("canonicalize scratch dir")
    }

    #[test]
    fn git_status_polls_once_until_the_completion_is_dispatched() {
        let mut app = offline_app();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            app.request_git_status();
            app.request_git_status();
            // Drain prior work on the sole blocking thread.
            tokio::task::spawn_blocking(|| {}).await.unwrap();
        });

        let action = app.actions_rx.try_recv().expect("Git poll completion");
        assert!(matches!(action, Action::GitStatusLoaded { .. }));
        assert!(matches!(
            app.actions_rx.try_recv(),
            Err(TryRecvError::Empty)
        ));
        assert!(app.git_status_in_flight);
        app.git_status.is_repo = true;
        app.dispatch(action);
        assert!(!app.git_status_in_flight);
        assert!(
            !app.git_status.is_repo,
            "the fixture directory has no repository"
        );
        std::fs::remove_dir_all(&app.workspace_root).unwrap();
    }

    #[test]
    fn git_status_discards_a_late_result_even_after_switching_back() {
        let mut app = offline_app();
        let original_root = PathBuf::from(&app.workspace_root);
        let other_root = scratch_dir("git-status");
        let generation = app.git_status_generation;
        app.git_status.is_repo = true;
        app.git_status_in_flight = true;

        assert!(app.set_active_project(other_root.clone()));
        assert!(!app.git_status.is_repo);
        assert!(app.git_status_in_flight);
        assert!(app.set_active_project(original_root.clone()));
        app.dispatch(Action::GitStatusLoaded {
            generation,
            status: git::Status {
                is_repo: true,
                branch: "stale".into(),
                ..Default::default()
            },
        });
        assert!(!app.git_status.is_repo);
        assert!(!app.git_status_in_flight);
        std::fs::remove_dir_all(original_root).unwrap();
        std::fs::remove_dir_all(other_root).unwrap();
    }

    /// Drive `run`'s tick path at its 30 Hz cadence over `span` of virtual
    /// time (monotonic from `start`, wall clock from `wall`), draining
    /// background actions the way the loop does, and count the frames it
    /// would paint. A painted frame records what the FLOW rail showed.
    fn painted_frames(
        app: &mut App,
        start: Instant,
        wall: chrono::DateTime<chrono::Utc>,
        span: Duration,
    ) -> usize {
        let tick = Duration::from_secs(1) / 30;
        let mut frames = 0;
        let mut now = start;
        while now + tick <= start + span {
            now += tick;
            let at = wall + chrono::Duration::from_std(now - start).unwrap();
            let mut dirty = app.on_tick(now, at);
            while let Ok(action) = app.actions_rx.try_recv() {
                dirty |= app.action_repaints(&action);
                app.dispatch(action);
            }
            if dirty {
                frames += 1;
                app.last_frame_at = now;
                app.flow.mark_clock_painted(at);
            }
        }
        frames
    }

    /// A workbench on an unchanging workspace whose repaint clock starts at
    /// `start`, with no notice waiting to expire.
    fn quiet_app(start: Instant) -> App {
        let mut app = offline_app();
        app.status.clear();
        app.clock_origin = start;
        app.last_frame_at = start;
        app.last_tree_scan = start;
        app
    }

    #[tokio::test]
    async fn idle_ticks_repaint_only_for_the_half_minute_age_refresh() {
        let (start, wall) = (Instant::now(), chrono::Utc::now());
        let mut app = quiet_app(start);
        // Every second re-runs the Files rescan and Git poll; an unchanged
        // workspace must not repaint for them.
        let frames = painted_frames(&mut app, start, wall, Duration::from_secs(10));
        assert_eq!(frames, 0);
        // Minute-granularity ages ("now", "2m") still refresh twice a minute.
        let ten = Duration::from_secs(10);
        let frames = painted_frames(&mut app, start + ten, wall, Duration::from_secs(50));
        assert_eq!(frames, 1);
        std::fs::remove_dir_all(&app.workspace_root).unwrap();
    }

    #[tokio::test]
    async fn a_busy_turn_alone_does_not_repaint() {
        let start = Instant::now();
        let mut app = quiet_app(start);
        let sid = AgentSessionId(uuid::Uuid::from_u128(1));
        app.dispatch(Action::SessionBound(sid));
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            session_id: sid,
            turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(2)),
            model: None,
        })));
        assert!(app.chat.is_busy());
        app.status.clear();
        // Was 300 frames: the tick gate repainted an unchanged transcript at
        // 30 Hz for as long as the turn ran. Streamed text and tool progress
        // arrive as actions and repaint on their own.
        let frames = painted_frames(&mut app, start, chrono::Utc::now(), Duration::from_secs(10));
        assert_eq!(frames, 0);
        std::fs::remove_dir_all(&app.workspace_root).unwrap();
    }

    #[tokio::test]
    async fn a_live_shell_alone_does_not_shorten_the_repaint_clock() {
        let mut app = quiet_app(Instant::now());
        app.dispatch(Action::Navigate(Nav::Terminal));
        if !app.pty.is_active() {
            // The runner could not start a PTY shell (no controlling pty, or
            // `$SHELL` unset with no /bin/zsh); there is no live shell to assert on.
            std::fs::remove_dir_all(&app.workspace_root).unwrap();
            return;
        }
        // PTY output repaints through `pty.tick()`; a silent shell does not.
        assert_eq!(app.clock_repaint_interval(), MINUTES_REPAINT);
        std::fs::remove_dir_all(&app.workspace_root).unwrap();
    }

    #[tokio::test]
    async fn dictation_repaints_at_spinner_cadence_not_tick_rate() {
        let start = Instant::now();
        let mut app = quiet_app(start);
        app.chat.update(&Action::DictationStart {
            id: 1,
            toggle: true,
        });
        assert!(app.chat.dictation_is_active());
        let frames = painted_frames(&mut app, start, chrono::Utc::now(), Duration::from_secs(3));
        assert!(
            (27..=30).contains(&frames),
            "about 10 fps for the 0.1 s timer and spinner, not 30: {frames} in 3 s"
        );
        std::fs::remove_dir_all(&app.workspace_root).unwrap();
    }

    #[test]
    fn unchanged_background_polls_do_not_repaint() {
        let mut app = offline_app();
        let unchanged = Action::GitStatusLoaded {
            generation: app.git_status_generation,
            status: app.git_status.clone(),
        };
        assert!(!app.action_repaints(&unchanged));
        let branch = git::Status {
            is_repo: true,
            branch: "main".into(),
            ..git::Status::default()
        };
        assert!(app.action_repaints(&Action::GitStatusLoaded {
            generation: app.git_status_generation,
            status: branch.clone(),
        }));
        assert!(
            !app.action_repaints(&Action::GitStatusLoaded {
                generation: app.git_status_generation + 1,
                status: branch,
            }),
            "a stale generation is discarded, so nothing on screen changes"
        );

        // Host and factory cards draw only on the FLOW rail.
        let sample: crate::shell::flow_panel::HostStatus =
            serde_json::from_value(serde_json::json!({ "available": true, "load1": 1.0 })).unwrap();
        let host = Action::FlowHost(Some(Box::new(sample)));
        assert!(!app.flow_rail_visible());
        assert!(!app.action_repaints(&host));
        app.show_tree = true;
        app.right_rail_mode = RightRailMode::Flow;
        assert!(app.action_repaints(&host));
        app.dispatch(host.clone());
        assert!(!app.action_repaints(&host), "same sample, same card");
        let factory = Action::FlowFactory(Some(crate::shell::flow_panel::FactoryCounts {
            working: 1,
            ci_wait: 2,
            queued: 3,
            needs_you: 4,
        }));
        assert!(app.action_repaints(&factory));
        assert!(!app.action_repaints(&Action::FlowFactory(None)));
        std::fs::remove_dir_all(&app.workspace_root).unwrap();
    }

    #[test]
    fn clock_repaints_lock_to_their_interval_grid() {
        let origin = Instant::now();
        let at = |ms: u64| origin + Duration::from_millis(ms);
        let every = Duration::from_millis(100);
        assert!(!clock_boundary_crossed(origin, at(0), at(99), every));
        assert!(clock_boundary_crossed(origin, at(0), at(100), every));
        // A frame drawn late in a slot does not push the next one back.
        assert!(!clock_boundary_crossed(origin, at(116), at(199), every));
        assert!(clock_boundary_crossed(origin, at(116), at(200), every));
        // 30 Hz ticks yield exactly 10 frames a second at a 100 ms interval.
        let tick = Duration::from_secs(1) / 30;
        let (mut last, mut frames) = (origin, 0);
        for n in 1..=300u32 {
            let now = origin + tick * n;
            if clock_boundary_crossed(origin, last, now, every) {
                frames += 1;
                last = now;
            }
        }
        assert_eq!(frames, 99, "every boundary from 0.1 s to 9.9 s, once");
    }

    #[test]
    fn cd_reroots_the_workbench_at_an_existing_directory() {
        // `/cd <dir>` is the runtime half of --project/OCEAN_PROJECT: new turns
        // mint against the new root and the file tree follows it.
        let mut app = offline_app();
        let before = app.workspace_root.clone();
        let target = scratch_dir("reroot");

        app.dispatch(Action::SwitchProject(target.to_string_lossy().into_owned()));

        assert_ne!(app.workspace_root, before, "the root must actually move");
        assert_eq!(app.workspace_root, target.to_string_lossy());
        assert!(
            app.status.contains(&target.to_string_lossy().to_string()),
            "the notice names where we landed: {}",
            app.status
        );
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn cd_resolves_a_relative_path_against_the_current_root_not_the_process_cwd() {
        // The distinction only shows up after a first `/cd`: the process cwd is
        // wherever the TUI was launched, while "here" is the active workspace.
        // Resolving against the process cwd would send the operator somewhere
        // unrelated (or fail) for a path that plainly exists beside them.
        let mut app = offline_app();
        let root = scratch_dir("relative-root");
        std::fs::create_dir_all(root.join("sub")).expect("create child dir");
        app.dispatch(Action::SwitchProject(root.to_string_lossy().into_owned()));
        assert_eq!(app.workspace_root, root.to_string_lossy());

        app.dispatch(Action::SwitchProject("sub".into()));

        assert_eq!(
            app.workspace_root,
            root.join("sub").to_string_lossy(),
            "a bare relative name resolves beside the active root"
        );

        // And `..` walks back up from there, not from the process cwd.
        app.dispatch(Action::SwitchProject("..".into()));
        assert_eq!(app.workspace_root, root.to_string_lossy());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cd_to_a_path_that_is_not_a_directory_leaves_the_workspace_alone() {
        // A typo, a deleted worktree, or a file path must report honestly and
        // change nothing — re-rooting at a bad path would leave the file tree
        // and graph scanning somewhere that cannot be read.
        let mut app = offline_app();
        let before = app.workspace_root.clone();
        let dir = scratch_dir("not-a-dir");
        let file = dir.join("notes.md");
        std::fs::write(&file, b"x").expect("write file");

        app.dispatch(Action::SwitchProject(
            dir.join("nope").to_string_lossy().into_owned(),
        ));
        assert_eq!(app.workspace_root, before, "a missing path moves nothing");
        assert!(
            app.status.starts_with("no such directory:"),
            "missing path says so: {}",
            app.status
        );

        app.dispatch(Action::SwitchProject(file.to_string_lossy().into_owned()));
        assert_eq!(app.workspace_root, before, "a file moves nothing");
        assert!(
            app.status.starts_with("not a directory:"),
            "a file says so: {}",
            app.status
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bare_cd_reports_the_current_workspace_without_moving() {
        let mut app = offline_app();
        let before = app.workspace_root.clone();

        app.dispatch(Action::SwitchProject(String::new()));

        assert_eq!(app.workspace_root, before);
        assert_eq!(app.status, format!("workspace: {before}"));
    }

    #[test]
    fn cd_expands_a_leading_tilde_against_home() {
        // Read-only: uses the ambient HOME rather than mutating the process
        // environment, which would race the other tests in this binary.
        let home = App::home_dir();
        let Ok(expected) = home.canonicalize() else {
            return; // no readable HOME in this environment; nothing to assert
        };
        let root = scratch_dir("tilde");

        assert_eq!(
            App::resolve_project_path("~", &root).expect("~ resolves"),
            expected
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn surface_handoff_url_shapes() {
        let id =
            AgentSessionId(uuid::Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap());

        // Desktop: the Tauri shell's registered `ocean://` deep link.
        assert_eq!(
            surface_handoff_url(SurfaceTarget::Desktop, id),
            "ocean://session/11111111-2222-4333-8444-555555555555"
        );
        // Web: the proxy base (env-overridable) carrying `?session=<id>`.
        let web = surface_handoff_url(SurfaceTarget::Web, id);
        assert!(web.starts_with("http"), "got: {web}");
        assert!(
            web.ends_with("/?session=11111111-2222-4333-8444-555555555555"),
            "got: {web}"
        );
        assert!(
            !web.contains("//?session"),
            "base join must be clean: {web}"
        );
    }

    #[test]
    fn reconnect_status_does_not_clear_active_chat_turn() {
        let mut app = offline_app();
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::nil()),
            session_id: AgentSessionId(uuid::Uuid::nil()),
            model: Some("test-model".into()),
        })));
        assert!(app.chat.is_busy(), "TurnStarted should mark chat busy");

        app.dispatch(Action::Status("stream reconnected".into()));

        assert_eq!(app.status, "stream reconnected");
        assert!(
            app.chat.is_busy(),
            "generic reconnect statuses must not end the active turn"
        );
    }

    #[test]
    fn transient_stream_gap_retains_exact_cancellation_target() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(7001));
        let turn_id = ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(7002));
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            turn_id,
            session_id,
            model: Some("test-model".into()),
        })));
        assert_eq!(app.active_request_id, Some(turn_id.0));

        app.dispatch(Action::AgentStreamGap(session_id));

        assert_eq!(
            app.active_request_id,
            Some(turn_id.0),
            "ordinary reconnect keeps the already-proven cancel target"
        );
    }

    fn esc_key() -> CrosstermEvent {
        CrosstermEvent::Key(crossterm::event::KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        ))
    }

    #[test]
    fn esc_from_a_side_rail_returns_to_chat_and_stops_the_running_turn() {
        for focus in [Focus::Tree, Focus::Sessions] {
            let mut app = offline_app();
            app.chat.adopt_active_turn();
            app.focus_to(focus);

            app.on_crossterm(esc_key());

            assert!(
                app.focus == Focus::Center,
                "Esc returns the keyboard to chat"
            );
            assert!(app.center == Center::Chat);
            assert!(
                app.interrupt_pending,
                "the same Esc arms the interrupt while a turn runs"
            );
        }
    }

    #[test]
    fn esc_from_a_side_rail_when_idle_only_returns_to_chat() {
        let mut app = offline_app();
        app.focus_to(Focus::Tree);

        app.on_crossterm(esc_key());

        assert!(app.focus == Focus::Center);
        assert!(!app.interrupt_pending);
        assert!(!app.status.contains("nothing is running"));
    }

    #[test]
    fn ctrl_c_interrupts_a_running_turn_and_clears_input_when_idle() {
        let ctrl_c = CrosstermEvent::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        ));
        let mut app = offline_app();
        app.chat.adopt_active_turn();
        app.focus_to(Focus::Center);

        app.on_crossterm(ctrl_c.clone());

        assert!(app.interrupt_pending);
        assert!(app.status.contains("stop armed"));

        // When idle in chat, Ctrl-C clears draft text without quitting.
        let mut idle = offline_app();
        idle.dispatch(Action::ComposerInsert("draft".into()));
        idle.on_crossterm(ctrl_c.clone());
        assert!(!idle.should_quit);
        assert!(idle.status.contains("input cleared"));
        idle.on_crossterm(ctrl_c);
        assert!(!idle.should_quit);
        assert!(idle.status.contains("Ctrl-Q"));
    }

    #[test]
    fn restart_while_a_turn_is_running_stays_in_the_tui() {
        let mut app = offline_app();
        app.chat.adopt_active_turn();
        assert!(app.chat.is_busy());
        app.dispatch(Action::Restart);
        assert_eq!(app.status, "turn running, /stop first or wait");
        assert!(!app.should_quit);
        assert!(!app.restart_requested);
        assert!(app.restart_plan.is_none());
        assert!(!app.resume.is_cleared());
        assert!(!app.interrupt_pending);
        assert!(app.chat.is_busy());
    }

    #[test]
    fn interrupt_finished_terminal_error_clears_active_request_id() {
        let mut app = offline_app();
        app.chat.adopt_active_turn();
        app.active_request_id = Some(uuid::Uuid::from_u128(7010));

        app.dispatch(Action::InterruptFinished(Err(
            "request is already terminal (Completed); cancel ignored".into(),
        )));

        assert_eq!(app.active_request_id, None);
        assert!(!app.interrupt_pending);
        assert!(app.status.contains("turn already ended"));
    }

    #[test]
    fn clicking_a_side_rail_keeps_the_keyboard_on_the_composer() {
        let mut app = offline_app();
        app.focus_to(Focus::Center);
        app.r_tree = Rect::new(100, 2, 30, 20);
        app.r_sessions = Rect::new(0, 2, 20, 20);

        for (column, row) in [(110, 5), (5, 5)] {
            app.on_crossterm(CrosstermEvent::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
            assert!(
                app.focus == Focus::Center,
                "a rail click at ({column},{row}) must not take keyboard focus"
            );
        }
    }

    fn cancelled_agent_event(session_id: AgentSessionId, turn_id: uuid::Uuid) -> Action {
        let mut action = finished_agent_event(session_id, turn_id);
        if let Action::AgentEvent(event) = &mut action {
            if let AgentTurnEvent::TurnFinished { status, .. } = event.as_mut() {
                *status = ocean_agent_sdk::AgentTurnStatus::Cancelled;
            }
        }
        action
    }

    fn assert_interrupt_send_submitted(app: &mut App) {
        assert!(app.pending_interrupt_send.is_none());
        assert!(app.chat.is_busy());
        assert!(app.chat.has_pending_turn_submission());
        // submit_turn creates this token, proving App dispatched SubmitPrompt.
        assert!(app.pending_permission_submit.is_some());
        let rendered = render_app_to_string(app, 140, 40);
        assert!(
            rendered.contains("⏹ interrupted — sent: replacement"),
            "{rendered}"
        );
        assert!(rendered.contains("keep queued  · queued"), "{rendered}");
    }

    #[tokio::test]
    async fn interrupt_send_waits_for_cancelled_turn_and_preserves_visible_queue() {
        // Exercise direct dispatch and both composer keyboard gestures.
        for gesture in 0..3 {
            let mut app = offline_app();
            let session_id = AgentSessionId(uuid::Uuid::from_u128(7100));
            let turn_id = uuid::Uuid::from_u128(7101);
            app.session_id = Some(session_id);
            app.chat.adopt_active_turn();
            app.active_request_id = Some(turn_id);
            app.chat.seed_queued_prompt_for_test("keep queued");
            if gesture == 0 {
                app.dispatch(Action::InterruptAndSend {
                    prompt: "replacement".into(),
                });
            } else {
                app.dispatch(Action::ComposerInsert("replacement".into()));
                app.focus_to(Focus::Center);
                let key = if gesture == 1 {
                    crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)
                } else {
                    crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
                };
                app.on_crossterm(CrosstermEvent::Key(key));
            }
            assert!(app.pending_interrupt_send.is_some());
            assert!(app.status.contains("interrupt requested"));
            assert!(!app.chat.has_pending_turn_submission());
            assert!(app.pending_permission_submit.is_none());
            assert_eq!(app.chat.paused_queued_prompt_count(), 1);
            app.dispatch(Action::InterruptFinished(Ok("cancelled".into())));
            assert!(
                app.pending_interrupt_send.is_some(),
                "cancel ACK is not turn end"
            );
            assert!(app.pending_permission_submit.is_none());

            app.dispatch(cancelled_agent_event(session_id, turn_id));

            assert_interrupt_send_submitted(&mut app);
            // The FIFO remains available only after the replacement finishes.
            app.dispatch(finished_agent_event(session_id, turn_id));
            assert!(app.chat.is_busy(), "old finish cannot settle replacement");
            assert!(render_app_to_string(&mut app, 140, 40).contains("keep queued"));
        }
    }

    #[tokio::test]
    async fn interrupt_send_pre_ack_survives_first_bind_and_cancels_on_either_id_path() {
        for use_ack in [false, true] {
            let mut app = offline_app();
            let session_id = AgentSessionId(uuid::Uuid::from_u128(7110));
            let turn_id = ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(7111));
            app.chat.seed_pending_submission_for_test(95);
            app.chat.seed_queued_prompt_for_test("keep queued");
            app.dispatch(Action::InterruptAndSend {
                prompt: "replacement".into(),
            });
            assert!(app.interrupt_pending);
            app.dispatch(Action::SessionBound(session_id));
            assert!(app.interrupt_pending);
            assert_eq!(
                app.pending_interrupt_send
                    .as_ref()
                    .unwrap()
                    .binding_generation,
                app.session_binding_generation
            );
            if !use_ack {
                app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
                    session_id,
                    turn_id,
                    model: None,
                })));
                assert!(app.status.contains("interrupt requested"));
                assert!(!app.interrupt_pending);
                assert!(app.pending_interrupt_send.is_some());
            }
            app.dispatch(Action::TurnAccepted {
                submission_id: 95,
                turn_id,
            });
            assert_eq!(app.active_request_id, Some(turn_id.0));
            assert!(!app.interrupt_pending);
            assert!(app.pending_interrupt_send.is_some());
            assert!(app.pending_permission_submit.is_none());
            app.dispatch(cancelled_agent_event(session_id, turn_id.0));
            assert_interrupt_send_submitted(&mut app);
            app.abort_model_config_task();
            if let Some(task) = app.stream_task.take() {
                task.abort();
            }
        }
    }

    #[tokio::test]
    async fn interrupt_send_finish_before_ack_waits_for_matching_acceptance() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(7120));
        let turn_id = uuid::Uuid::from_u128(7121);
        app.session_id = Some(session_id);
        app.chat.seed_pending_submission_for_test(96);
        app.chat.seed_queued_prompt_for_test("keep queued");
        app.dispatch(Action::InterruptAndSend {
            prompt: "replacement".into(),
        });
        app.dispatch(cancelled_agent_event(session_id, turn_id));
        assert!(app.pending_interrupt_send.is_some());
        assert!(app.pending_permission_submit.is_none());
        app.dispatch(Action::TurnAccepted {
            submission_id: 96,
            turn_id: ocean_agent_sdk::AgentTurnId(turn_id),
        });
        assert_interrupt_send_submitted(&mut app);
    }

    #[tokio::test]
    async fn interrupt_send_definite_send_failure_settles_armed_replacement() {
        let mut app = offline_app();
        app.chat.seed_pending_submission_for_test(97);
        app.chat.seed_queued_prompt_for_test("keep queued");
        app.dispatch(Action::InterruptAndSend {
            prompt: "replacement".into(),
        });
        app.dispatch(Action::TurnSendFailed {
            submission_id: 97,
            prompt: "root".into(),
            err: "not admitted".into(),
        });
        assert_interrupt_send_submitted(&mut app);
    }

    #[tokio::test]
    async fn interrupt_send_idle_sync_settles_without_draining_queue() {
        for compact in [false, true] {
            let mut app = offline_app();
            let session_id = AgentSessionId(uuid::Uuid::from_u128(7130));
            app.session_id = Some(session_id);
            let compact_generations = compact.then(|| arm_compact(&mut app, session_id));
            app.chat.adopt_active_turn();
            app.chat.seed_queued_prompt_for_test("keep queued");
            app.dispatch(Action::InterruptAndSend {
                prompt: "replacement".into(),
            });
            let action =
                if let Some((binding_generation, operation_generation)) = compact_generations {
                    Action::CompactReloadFinished {
                        session_id,
                        binding_generation,
                        operation_generation,
                        result: Ok(sync_success(session_id, "settled", 7131)),
                    }
                } else {
                    Action::SessionActivityProbeFinished {
                        session_id,
                        binding_generation: app.session_binding_generation,
                        probe_generation: app.session_activity_probe_generation,
                        after_busy_rejection: false,
                        active_was_observed: true,
                        result: Ok(sync_success(session_id, "settled", 7131)),
                    }
                };
            app.dispatch(action);
            assert_interrupt_send_submitted(&mut app);
            if let Some(task) = app.stream_task.take() {
                task.abort();
            }
        }
    }

    #[tokio::test]
    async fn interrupt_send_plain_stop_new_and_session_switch_discard_pending_prompt() {
        for cleanup in 0..5 {
            let mut app = offline_app();
            let session_id = AgentSessionId(uuid::Uuid::from_u128(7140));
            let turn_id = uuid::Uuid::from_u128(7141);
            app.session_id = Some(session_id);
            app.chat.adopt_active_turn();
            app.active_request_id = Some(turn_id);
            app.dispatch(Action::InterruptAndSend {
                prompt: "stale replacement".into(),
            });
            match cleanup {
                0 => app.dispatch(Action::InterruptTurn),
                1 => app.dispatch(Action::NewSession),
                2 => app.dispatch(Action::RequestNewSession { cwd: None }),
                3 => app.dispatch(Action::SessionBound(AgentSessionId(uuid::Uuid::from_u128(
                    7142,
                )))),
                _ => app.dispatch(Action::ResumeSession {
                    id: session_id,
                    cwd: PathBuf::from(&app.workspace_root),
                }),
            }
            assert!(app.pending_interrupt_send.is_none());
            app.dispatch(cancelled_agent_event(session_id, turn_id));
            assert!(app.pending_permission_submit.is_none());
            assert!(!render_app_to_string(&mut app, 140, 40).contains("sent: stale replacement"));
            app.abort_model_config_task();
            if let Some(task) = app.stream_task.take() {
                task.abort();
            }
        }
    }

    #[tokio::test]
    async fn interrupt_send_failed_cancel_discards_prompt_but_terminal_cancel_error_keeps_it() {
        for already_ended in [false, true] {
            let mut app = offline_app();
            let session_id = AgentSessionId(uuid::Uuid::from_u128(7150));
            let turn_id = uuid::Uuid::from_u128(7151);
            app.session_id = Some(session_id);
            app.chat.adopt_active_turn();
            app.active_request_id = Some(turn_id);
            app.chat.seed_queued_prompt_for_test("keep queued");
            app.dispatch(Action::InterruptAndSend {
                prompt: "replacement".into(),
            });
            app.dispatch(Action::InterruptFinished(Err(if already_ended {
                "request is already terminal".into()
            } else {
                "cancel unavailable".into()
            })));
            assert_eq!(app.pending_interrupt_send.is_some(), already_ended);
            app.dispatch(cancelled_agent_event(session_id, turn_id));
            if already_ended {
                assert_interrupt_send_submitted(&mut app);
            } else {
                assert!(app.pending_permission_submit.is_none());
                assert!(!app.chat.is_busy());
            }
        }
    }

    #[tokio::test]
    async fn interrupt_send_generation_mismatch_discards_replacement_and_idle_sends_immediately() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(7160));
        app.session_id = Some(session_id);
        app.chat.adopt_active_turn();
        app.dispatch(Action::InterruptAndSend {
            prompt: "stale".into(),
        });
        app.session_binding_generation += 1;
        app.dispatch(cancelled_agent_event(
            session_id,
            uuid::Uuid::from_u128(7161),
        ));
        assert!(app.pending_interrupt_send.is_none());
        assert!(app.pending_permission_submit.is_none());
        app.chat.seed_queued_prompt_for_test("keep queued");
        app.dispatch(Action::InterruptAndSend {
            prompt: "replacement".into(),
        });
        assert_interrupt_send_submitted(&mut app);
    }

    #[test]
    fn interrupt_before_request_id_arms_instead_of_becoming_a_noop() {
        let mut app = offline_app();
        app.chat.adopt_active_turn();

        app.dispatch(Action::InterruptTurn);

        assert!(app.interrupt_pending);
        assert!(app.status.contains("stop armed"));
        assert_eq!(app.active_request_id, None);
    }

    #[tokio::test]
    async fn accepted_ack_fires_an_armed_interrupt_with_the_exact_request_id() {
        let mut app = offline_app();
        let turn_id = ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(7003));
        app.chat.seed_pending_submission_for_test(91);
        app.interrupt_pending = true;

        app.dispatch(Action::TurnAccepted {
            submission_id: 91,
            turn_id,
        });

        assert_eq!(app.active_request_id, Some(turn_id.0));
        assert!(!app.interrupt_pending);
        assert!(app.status.contains("interrupt requested"));
    }

    #[tokio::test]
    async fn first_session_bind_preserves_pre_ack_interrupt_until_acceptance() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(7007));
        let turn_id = ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(7008));
        app.chat.seed_pending_submission_for_test(93);
        app.interrupt_pending = true;

        app.bind_session(session_id);
        assert!(app.interrupt_pending, "first bind must preserve armed stop");
        app.dispatch(Action::TurnAccepted {
            submission_id: 93,
            turn_id,
        });

        assert_eq!(app.active_request_id, Some(turn_id.0));
        assert!(!app.interrupt_pending);
        assert!(app.status.contains("interrupt requested"));
        app.abort_model_config_task();
        if let Some(task) = app.stream_task.take() {
            task.abort();
        }
    }

    #[tokio::test]
    async fn replay_invalidation_preserves_pre_ack_interrupt_while_submission_is_busy() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(7009));
        app.session_id = Some(session_id);
        app.session_binding_generation = 4;
        app.chat.seed_pending_submission_for_test(94);
        app.interrupt_pending = true;

        app.handle_session_invalidation(session_id, 4, "replaying");

        assert!(
            app.interrupt_pending,
            "replay reset invalidates only the id, not the stop intent"
        );
    }

    #[tokio::test]
    async fn older_finish_cannot_disarm_stop_for_newer_pre_ack_submission() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(7004));
        let old_turn = ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(7005));
        let new_turn = ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(7006));
        app.session_id = Some(session_id);
        app.chat.seed_pending_submission_for_test(92);
        app.interrupt_pending = true;

        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnFinished {
            session_id,
            turn_id: old_turn,
            status: ocean_agent_sdk::AgentTurnStatus::Completed,
            error: None,
            stop_reason: None,
            model_rounds: None,
            wall_ms: Some(1),
            output_tokens: None,
            input_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: None,
            tokens_per_second: None,
            context_usage: None,
        })));

        assert!(
            app.interrupt_pending,
            "older finish must not consume stop intent"
        );
        assert!(app.chat.is_busy(), "newer submission is still awaiting ACK");

        app.dispatch(Action::TurnAccepted {
            submission_id: 92,
            turn_id: new_turn,
        });

        assert_eq!(app.active_request_id, Some(new_turn.0));
        assert!(!app.interrupt_pending);
        assert!(app.status.contains("interrupt requested"));
    }

    #[test]
    fn tab_reaches_chat_palette_completion_instead_of_cycling_focus() {
        let mut app = offline_app();
        for c in "/mod".chars() {
            app.on_crossterm(key_event(KeyCode::Char(c)));
        }

        app.on_crossterm(key_event(KeyCode::Tab));

        assert!(app.focus == Focus::Center, "Tab should not cycle focus");
        assert!(app.center == Center::Chat, "chat should remain active");
        let screen = render_app_to_string(&mut app, 100, 28);
        assert!(
            screen.contains("/model"),
            "Tab should complete the selected slash command in the composer, got: {screen:?}"
        );
    }

    // ── welcome provider line ────────────────────────────────────────────────

    #[test]
    fn welcome_provider_line_zero_configured() {
        // When no providers are in the env or auth file, the welcome line
        // should prompt the user to log in.
        let rows: Vec<ProviderRow> = PROVIDER_TABLE
            .iter()
            .map(|(section, label, block_key, env_vars)| ProviderRow {
                section: *section,
                label,
                block_key,
                env_vars,
                status: "not configured".into(),
            })
            .collect();
        let n_configured = rows.iter().filter(|r| r.status != "not configured").count();
        assert_eq!(n_configured, 0);
    }

    #[test]
    fn login_popup_separates_voice_credentials_from_agent_models() {
        let mut app = offline_app();
        app.providers_rows = PROVIDER_TABLE
            .iter()
            .map(|(section, label, block_key, env_vars)| ProviderRow {
                section: *section,
                label,
                block_key,
                env_vars,
                status: "not configured".into(),
            })
            .collect();
        app.providers_open = true;

        let screen = render_app_to_string(&mut app, 100, 30);
        assert!(screen.contains("AGENT MODELS"));
        assert!(screen.contains("VOICE MODELS"));
        assert!(screen.contains("xAI Voice"));
        assert!(screen.contains("OpenAI Realtime"));

        let realtime = app
            .providers_rows
            .iter()
            .find(|row| row.block_key == "openai-realtime")
            .expect("dedicated realtime row");
        assert_eq!(realtime.section, ProviderSection::Voice);
        assert_ne!(realtime.block_key, "openai");
        assert!(!realtime.is_oauth());
    }

    #[test]
    fn login_popup_keeps_short_headings_bound_to_auth_blocks() {
        let rows = App::build_provider_rows();
        for (key, heading, oauth) in [
            ("claude-code", "Claude", true),
            ("openai-codex", "Codex", true),
            ("openai-chatgpt", "ChatGPT", true),
            ("glm", "GLM", false),
            ("kimi-coding", "Kimi", false),
            ("kimi", "Moonshot", false),
            ("google", "Gemini", false),
            ("openai", "OpenAI", false),
        ] {
            let row = rows.iter().find(|row| row.block_key == key).unwrap();
            assert_eq!(row.label, heading);
            assert_eq!(row.is_oauth(), oauth);
        }
    }

    #[test]
    fn login_popup_exposes_kimi_k3_coding_credential() {
        let row = PROVIDER_TABLE
            .iter()
            .find(|(_, _, block_key, _)| *block_key == "kimi-coding")
            .expect("dedicated Kimi coding-plan row");
        assert_eq!(row.0, ProviderSection::Agent);
        assert_eq!(row.1, "Kimi");
        assert_eq!(row.3, &["KIMI_CODING_API_KEY", "OCEAN_KIMI_CODING_KEY"]);
    }

    #[test]
    fn login_popup_lists_subscription_cli_logins_under_their_own_section() {
        // Grok + Antigravity own their sign-in; the popup must still show them,
        // under a dedicated heading, never as key-entry or OAuth rows.
        let table: Vec<_> = PROVIDER_TABLE
            .iter()
            .map(|(section, label, key, _)| (*section, *label, *key))
            .collect();
        for (key, label, command) in [
            ("grok", "Grok CLI", "grok login"),
            ("antigravity", "Antigravity", "agy login"),
        ] {
            let row = table
                .iter()
                .find(|(_, _, k)| *k == key)
                .unwrap_or_else(|| panic!("{key} row"));
            assert_eq!(row.0, ProviderSection::Cli);
            assert_eq!(row.1, label);
            let probe = ProviderRow {
                section: row.0,
                label: row.1,
                block_key: row.2,
                env_vars: &[],
                status: String::new(),
            };
            assert!(probe.is_cli());
            assert!(!probe.is_oauth());
            assert_eq!(probe.cli_login_command(), Some(command));
        }
        // A row is never both a CLI login and an OAuth login.
        for (section, label, key, _) in PROVIDER_TABLE {
            let probe = ProviderRow {
                section: *section,
                label,
                block_key: key,
                env_vars: &[],
                status: String::new(),
            };
            assert!(!(probe.is_cli() && probe.is_oauth()), "{key}");
        }
        // Rendering: the heading appears and the rows land under it.
        let mut app = offline_app();
        app.providers_rows = PROVIDER_TABLE
            .iter()
            .map(|(section, label, block_key, env_vars)| ProviderRow {
                section: *section,
                label,
                block_key,
                env_vars,
                status: if *section == ProviderSection::Cli {
                    "cli signed in".into()
                } else {
                    "not configured".into()
                },
            })
            .collect();
        app.providers_open = true;
        let screen = render_app_to_string(&mut app, 100, 30);
        assert!(screen.contains("CLI LOGINS"));
        assert!(screen.contains("Grok CLI"));
        assert!(screen.contains("Antigravity"));
        assert!(screen.contains("cli signed in"));
        let cli_at = screen.find("CLI LOGINS").unwrap();
        let agent_at = screen.find("AGENT MODELS").unwrap();
        let voice_at = screen.find("VOICE MODELS").unwrap();
        assert!(agent_at < cli_at && cli_at < voice_at, "section order");
    }

    #[test]
    fn native_cli_status_labels_are_distinct_per_state() {
        use ocean_providers::NativeCliStatus;
        assert_eq!(
            native_cli_status_label(NativeCliStatus::Ready),
            "cli signed in"
        );
        assert_eq!(
            native_cli_status_label(NativeCliStatus::Unauthenticated),
            "cli not signed in"
        );
        assert_eq!(
            native_cli_status_label(NativeCliStatus::OutOfCredit),
            "cli out of credit"
        );
        assert_eq!(
            native_cli_status_label(NativeCliStatus::Unavailable),
            "cli not installed"
        );
        assert!(provider_status_is_ok("cli signed in"));
        assert!(!provider_status_is_ok("cli not signed in"));
        assert!(provider_status_is_ok("oauth ok"));
    }

    #[test]
    fn cli_login_row_enter_points_at_the_cli_instead_of_key_entry() {
        // Enter on a CLI row must not open the masked API-key prompt.
        let mut app = offline_app();
        app.providers_rows = PROVIDER_TABLE
            .iter()
            .map(|(section, label, block_key, env_vars)| ProviderRow {
                section: *section,
                label,
                block_key,
                env_vars,
                status: "cli signed in".into(),
            })
            .collect();
        app.providers_open = true;
        app.providers_sel = app
            .providers_rows
            .iter()
            .position(|row| row.block_key == "grok")
            .unwrap();
        app.providers_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(matches!(app.providers_mode, ProvidersMode::List));
        assert!(!app.providers_open);
        assert!(app.status.contains("grok login"), "{}", app.status);
    }

    #[test]
    fn short_login_popup_scrolls_to_selected_voice_row() {
        let mut app = offline_app();
        app.providers_rows = App::build_provider_rows();
        app.providers_open = true;
        app.providers_sel = app
            .providers_rows
            .iter()
            .position(|row| row.block_key == "openai-realtime")
            .expect("realtime voice row");

        let screen = render_app_to_string(&mut app, 80, 12);
        assert!(screen.contains("VOICE MODELS"));
        assert!(screen.contains("OpenAI Realtime"));
    }

    #[test]
    fn refresh_provider_line_is_condition_only_never_ready_count() {
        // The welcome line is a terse configuration condition ONLY when zero
        // providers are configured — configured credentials must never be
        // rendered as a `ready · N providers` runtime-health claim.
        let mut app = offline_app();
        app.refresh_welcome_provider_line();
        let after = app.chat.welcome_provider_line.clone();
        match &after {
            None => {} // providers configured in this environment: no line
            Some(line) => assert_eq!(line, "provider configuration required"),
        }
        // And it produces consistent output for the same state.
        app.refresh_welcome_provider_line();
        assert_eq!(app.chat.welcome_provider_line, after, "idempotent");
    }

    // ── typed health ────────────────────────────────────────────────────────

    #[test]
    fn health_sources_clear_independently_through_dispatch() {
        let mut app = offline_app();
        app.dispatch(Action::HealthDegraded {
            source: HealthSource::Daemon,
            condition: "daemon offline".into(),
        });
        app.dispatch(Action::HealthDegraded {
            source: HealthSource::Sse,
            condition: "stream reconnecting".into(),
        });
        // An unrelated notice must not clear typed health.
        app.dispatch(Action::Status("copied".into()));
        assert_eq!(app.health.effective(), Some("daemon offline"));
        // Daemon recovery clears ONLY its source — the stream stays degraded.
        app.dispatch(Action::HealthRecovered(HealthSource::Daemon));
        assert_eq!(app.health.effective(), Some("stream reconnecting"));
        app.dispatch(Action::HealthRecovered(HealthSource::Sse));
        assert_eq!(app.health.effective(), None, "all sources healthy");
    }

    /// `/thinking high` used to change the level with no sign that it had.
    #[test]
    fn setting_the_thinking_level_is_acknowledged() {
        let mut app = offline_app();
        app.dispatch(Action::SetThinking(Some(ThinkingLevel::High)));
        assert_eq!(app.thinking_override, Some(ThinkingLevel::High));
        assert_eq!(app.status, "thinking \u{2192} high");
        app.dispatch(Action::SetThinking(None));
        assert_eq!(app.status, "thinking \u{2192} default");
    }

    // ── transient notices + instant model selection ──────────────────────────

    #[test]
    fn status_notice_expires_back_to_model_only() {
        let mut app = offline_app();
        app.dispatch(Action::SetModel("kimi-k3".into()));
        app.dispatch(Action::Status("api key saved".into()));
        let segs = status::segments(&app.status_data(), 120);
        assert!(
            segs.iter().any(|s| s.text == "api key saved"),
            "a fresh notice renders on the row"
        );
        // One instant short of the TTL the notice survives …
        assert!(!app.expire_status(app.status_at + STATUS_TTL - Duration::from_millis(1)));
        // … at the TTL it clears and the idle row is model-only again.
        assert!(app.expire_status(app.status_at + STATUS_TTL));
        let segs = status::segments(&app.status_data(), 120);
        let texts: Vec<&str> = segs.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts, vec!["kimi-k3"], "idle row returns to model-only");
    }

    #[test]
    fn footer_shows_rec_during_active_recording_and_clears_on_stop_or_cancel() {
        let mut app = offline_app();
        app.dispatch(Action::SetModel("kimi-k3".into()));

        let render_footer = |app: &mut App| -> String {
            let backend = ratatui::backend::TestBackend::new(100, 1);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| app.draw_status(frame, Rect::new(0, 0, 100, 1)))
                .unwrap();
            let buf = terminal.backend().buffer();
            (0..100).map(|x| buf[(x, 0)].symbol()).collect()
        };

        assert!(app.status_data().recording.is_none());
        assert!(!render_footer(&mut app).contains("REC"));

        // Starting (opening mic) does not show REC yet.
        app.chat.update(&Action::DictationStart {
            id: 1,
            toggle: true,
        });
        assert!(app.status_data().recording.is_none());
        assert!(!render_footer(&mut app).contains("REC"));

        // Active recording populates StatusData.recording and renders REC in the footer.
        app.chat.update(&Action::DictationCaptureStarted { id: 1 });
        app.chat
            .update(&Action::DictationLevel { id: 1, level: 0.65 });
        assert!(app.status_data().recording.is_some());
        let footer = render_footer(&mut app);
        assert!(footer.contains("REC 0:"), "footer={footer:?}");

        // Stopping (transcribing) clears the footer REC indicator.
        app.chat.update(&Action::DictationStop { id: 1 });
        assert!(app.status_data().recording.is_none());
        assert!(!render_footer(&mut app).contains("REC"));

        // Cancelling an active recording also clears the footer REC indicator.
        app.chat.update(&Action::DictationStart {
            id: 2,
            toggle: false,
        });
        app.chat.update(&Action::DictationCaptureStarted { id: 2 });
        assert!(render_footer(&mut app).contains("REC 0:"));
        app.chat.update(&Action::DictationCancel { id: 2 });
        assert!(app.status_data().recording.is_none());
        assert!(!render_footer(&mut app).contains("REC"));
    }

    #[test]
    fn model_selection_updates_status_and_authority_immediately() {
        let mut app = offline_app();
        // `/model <id>` — before any TurnStarted names a model.
        app.dispatch(Action::SetModel("glm-5".into()));
        assert_eq!(app.status_data().model, Some("glm-5"));
        assert_eq!(app.model_config_generation, 1);
        // The `/models` picker must use that same authoritative action path,
        // rather than only changing the footer's local projection.
        app.models_entries = vec![entry("deepseek-v4-pro", "deepseek", true)];
        app.models_sel = 0;
        app.models_apply();
        assert_eq!(app.status_data().model, Some("deepseek-v4-pro"));
        assert_eq!(app.model_config_generation, 2);
        assert!(app.pending_model_pin.is_none());
        assert!(app.model_config_task.is_none());
        for ch in "first prompt".chars() {
            assert!(app
                .chat
                .handle_key(crossterm::event::KeyEvent::new(
                    KeyCode::Char(ch),
                    KeyModifiers::NONE,
                ))
                .is_none());
        }
        assert!(matches!(
            app.chat
                .handle_key(crossterm::event::KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                )),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "first prompt"
        ));
    }

    #[tokio::test]
    async fn api_pin_requires_matching_provider_authority_for_same_wire_model() {
        let mut app = offline_app();
        let session = AgentSessionId(uuid::Uuid::from_u128(519));
        app.session_id = Some(session);
        app.dispatch(Action::SetModel("openai/gpt-6-astra".into()));
        assert!(app.pending_model_pin.is_some());
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::SessionConfigChanged {
                session_id: session,
                model: "gpt-6-astra".into(),
                provider: "openai-codex".into(),
                config_revision: 11,
            },
        )));
        assert!(
            app.pending_model_pin.is_some(),
            "same wire model on another auth is not the requested pin"
        );
        assert_eq!(
            app.authoritative_model.as_deref(),
            Some("openai-codex/gpt-6-astra")
        );
        assert_eq!(app.model_override.as_deref(), Some("openai/gpt-6-astra"));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::SessionConfigChanged {
                session_id: session,
                model: "gpt-6-astra".into(),
                provider: "openai".into(),
                config_revision: 12,
            },
        )));
        assert!(app.pending_model_pin.is_none());
        assert_eq!(
            app.authoritative_model.as_deref(),
            Some("openai/gpt-6-astra")
        );
    }

    #[tokio::test]
    async fn session_model_resolution_installs_only_current_authority() {
        use crate::shell::client::SessionConfigResponse;

        let mut app = offline_app();
        let current = AgentSessionId(uuid::Uuid::from_u128(501));
        app.session_id = Some(current);
        app.model_config_generation = 7;
        app.model_override = Some("deepseek/deepseek-v4-pro".into());
        app.model_config_task = Some(ModelConfigTask {
            session_id: current,
            generation: 7,
            kind: ModelConfigTaskKind::Load,
            queue_pause_generation: None,
            handle: tokio::spawn(async {}),
        });

        app.dispatch(Action::SessionModelResolved {
            session_id: current,
            generation: 7,
            requested: None,
            result: Ok(SessionConfigResponse {
                session_id: current,
                model: "claude-opus-4-6".into(),
                config_revision: 10,
            }),
        });
        assert_eq!(app.model_override.as_deref(), Some("claude-opus-4-6"));

        app.dispatch(Action::SessionModelResolved {
            session_id: current,
            generation: 6,
            requested: None,
            result: Ok(SessionConfigResponse {
                session_id: current,
                model: "deepseek/deepseek-v4-pro".into(),
                config_revision: 9,
            }),
        });
        assert_eq!(
            app.model_override.as_deref(),
            Some("claude-opus-4-6"),
            "a late config load cannot snap the picker back"
        );
    }

    #[tokio::test]
    async fn scoped_session_config_change_updates_model_without_transcript_sync() {
        use crate::shell::client::SessionConfigResponse;

        let mut app = offline_app();
        let current = AgentSessionId(uuid::Uuid::from_u128(502));
        app.session_id = Some(current);
        app.model_override = Some("google/gemini-2.0-flash".into());
        app.model_config_generation = 7;
        app.model_config_task = Some(ModelConfigTask {
            session_id: current,
            generation: 7,
            kind: ModelConfigTaskKind::Load,
            queue_pause_generation: None,
            handle: tokio::spawn(async {}),
        });

        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::SessionConfigChanged {
                session_id: current,
                model: "openai-codex/gpt-5.6-sol".into(),
                provider: "openai-codex".into(),
                config_revision: 11,
            },
        )));

        assert_eq!(
            app.model_override.as_deref(),
            Some("openai-codex/gpt-5.6-sol")
        );
        assert!(!app.sessions_requiring_sync.contains(&current));
        assert_eq!(app.compacting_session, None);
        assert!(app.model_config_task.is_none());

        app.dispatch(Action::SessionModelResolved {
            session_id: current,
            generation: 7,
            requested: None,
            result: Ok(SessionConfigResponse {
                session_id: current,
                model: "google/gemini-2.0-flash".into(),
                config_revision: 10,
            }),
        });
        assert_eq!(
            app.model_override.as_deref(),
            Some("openai-codex/gpt-5.6-sol"),
            "stale binding GET cannot overwrite a newer config event"
        );
    }

    #[tokio::test]
    async fn successful_model_response_without_sse_event_retires_pin_and_releases_its_barrier() {
        use crate::shell::client::SessionConfigResponse;

        let mut app = offline_app();
        let current = AgentSessionId(uuid::Uuid::from_u128(506));
        app.session_id = Some(current);
        app.model_config_generation = 1;
        app.model_override = Some("deepseek/deepseek-v4-flash".into());
        let queue_pause_generation = app.chat.pause_queued_prompts_for_model();
        app.chat.seed_queued_prompt_for_test("run after pin");
        app.pending_model_pin = Some(PendingModelPin {
            session_id: Some(current),
            model: "deepseek/deepseek-v4-flash".into(),
            generation: 1,
            queue_pause_generation,
        });
        app.model_config_task = Some(ModelConfigTask {
            session_id: current,
            generation: 1,
            kind: ModelConfigTaskKind::Save,
            queue_pause_generation: Some(queue_pause_generation),
            handle: tokio::spawn(async {}),
        });

        app.dispatch(Action::SessionModelResolved {
            session_id: current,
            generation: 1,
            requested: Some("deepseek/deepseek-v4-flash".into()),
            result: Ok(SessionConfigResponse {
                session_id: current,
                model: "deepseek/deepseek-v4-flash".into(),
                config_revision: 4,
            }),
        });

        assert!(app.pending_model_pin.is_none());
        assert_eq!(app.model_config_revision, Some(4));
        assert_eq!(
            app.authoritative_model.as_deref(),
            Some("deepseek/deepseek-v4-flash")
        );
        assert_eq!(app.chat.paused_queued_prompt_count(), 0);
        assert!(
            app.chat.is_busy(),
            "matching HTTP authority released one prompt"
        );
    }

    #[tokio::test]
    async fn matching_config_event_survives_lost_http_ack_and_releases_model_barrier() {
        let mut app = offline_app();
        let current = AgentSessionId(uuid::Uuid::from_u128(508));
        app.session_id = Some(current);
        app.model_config_generation = 1;
        app.model_override = Some("openai-codex/gpt-5.6-terra".into());
        let queue_pause_generation = app.chat.pause_queued_prompts_for_model();
        app.chat
            .seed_queued_prompt_for_test("run after event authority");
        app.pending_model_pin = Some(PendingModelPin {
            session_id: Some(current),
            model: "openai-codex/gpt-5.6-terra".into(),
            generation: 1,
            queue_pause_generation,
        });
        app.model_config_task = Some(ModelConfigTask {
            session_id: current,
            generation: 1,
            kind: ModelConfigTaskKind::Save,
            queue_pause_generation: Some(queue_pause_generation),
            handle: tokio::spawn(async {}),
        });
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::SessionConfigChanged {
                session_id: current,
                model: "openai-codex/gpt-5.6-terra".into(),
                provider: "openai-codex".into(),
                config_revision: 4,
            },
        )));

        let finalize = app
            .actions_rx
            .try_recv()
            .expect("matching event queues independent finalization");
        assert!(matches!(finalize, Action::FinalizeObservedModelPin { .. }));
        app.dispatch(finalize);
        app.dispatch(Action::SessionModelResolved {
            session_id: current,
            generation: 1,
            requested: Some("openai-codex/gpt-5.6-terra".into()),
            result: Err("response connection closed".into()),
        });

        assert!(app.pending_model_pin.is_none());
        assert_eq!(app.model_config_revision, Some(4));
        assert_eq!(app.chat.paused_queued_prompt_count(), 0);
        assert!(app.chat.is_busy());
        assert!(app.status.contains("model pinned"));
    }

    #[tokio::test]
    async fn matching_config_event_after_http_error_retires_reconciling_pin() {
        let mut app = offline_app();
        let current = AgentSessionId(uuid::Uuid::from_u128(510));
        app.session_id = Some(current);
        app.model_config_generation = 1;
        app.model_override = Some("openai-codex/gpt-5.6-terra".into());
        let queue_pause_generation = app.chat.pause_queued_prompts_for_model();
        app.chat.seed_queued_prompt_for_test("run after late event");
        app.pending_model_pin = Some(PendingModelPin {
            session_id: Some(current),
            model: "openai-codex/gpt-5.6-terra".into(),
            generation: 1,
            queue_pause_generation,
        });
        app.model_config_task = Some(ModelConfigTask {
            session_id: current,
            generation: 1,
            kind: ModelConfigTaskKind::Save,
            queue_pause_generation: Some(queue_pause_generation),
            handle: tokio::spawn(async {}),
        });

        app.dispatch(Action::SessionModelResolved {
            session_id: current,
            generation: 1,
            requested: Some("openai-codex/gpt-5.6-terra".into()),
            result: Err("response connection closed".into()),
        });
        assert!(app.pending_model_pin.is_some());
        assert!(app
            .model_config_task
            .as_ref()
            .is_some_and(|task| { task.kind == ModelConfigTaskKind::Load }));

        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::SessionConfigChanged {
                session_id: current,
                model: "openai-codex/gpt-5.6-terra".into(),
                provider: "openai-codex".into(),
                config_revision: 4,
            },
        )));
        let finalize = app
            .actions_rx
            .try_recv()
            .expect("late matching event queues finalization");
        assert!(matches!(finalize, Action::FinalizeObservedModelPin { .. }));
        app.dispatch(finalize);

        assert!(app.pending_model_pin.is_none());
        assert!(app.model_config_task.is_none());
        assert_eq!(app.chat.paused_queued_prompt_count(), 0);
        assert!(app.chat.is_busy());
    }

    #[tokio::test]
    async fn mismatching_event_does_not_abort_model_reconciliation() {
        use crate::shell::client::SessionConfigResponse;

        let mut app = offline_app();
        let current = AgentSessionId(uuid::Uuid::from_u128(512));
        app.session_id = Some(current);
        app.model_config_generation = 1;
        app.model_override = Some("openai-codex/gpt-5.6-terra".into());
        let queue_pause_generation = app.chat.pause_queued_prompts_for_model();
        app.chat
            .seed_queued_prompt_for_test("wait for reconciliation");
        app.pending_model_pin = Some(PendingModelPin {
            session_id: Some(current),
            model: "openai-codex/gpt-5.6-terra".into(),
            generation: 1,
            queue_pause_generation,
        });
        app.model_config_task = Some(ModelConfigTask {
            session_id: current,
            generation: 1,
            kind: ModelConfigTaskKind::Save,
            queue_pause_generation: Some(queue_pause_generation),
            handle: tokio::spawn(async {}),
        });
        app.dispatch(Action::SessionModelResolved {
            session_id: current,
            generation: 1,
            requested: Some("openai-codex/gpt-5.6-terra".into()),
            result: Err("response connection closed".into()),
        });

        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::SessionConfigChanged {
                session_id: current,
                model: "openai-codex/gpt-5.6-sol".into(),
                provider: "openai-codex".into(),
                config_revision: 5,
            },
        )));
        assert!(app.pending_model_pin.is_some());
        assert!(app
            .model_config_task
            .as_ref()
            .is_some_and(|task| { task.kind == ModelConfigTaskKind::Load }));
        assert_eq!(
            app.model_override.as_deref(),
            Some("openai-codex/gpt-5.6-terra")
        );
        assert_eq!(
            app.authoritative_model.as_deref(),
            Some("openai-codex/gpt-5.6-sol")
        );

        app.dispatch(Action::SessionModelResolved {
            session_id: current,
            generation: 1,
            requested: None,
            result: Ok(SessionConfigResponse {
                session_id: current,
                model: "openai-codex/gpt-5.6-sol".into(),
                config_revision: 5,
            }),
        });
        assert!(app.pending_model_pin.is_none());
        assert_eq!(
            app.model_override.as_deref(),
            Some("openai-codex/gpt-5.6-sol")
        );
        assert_eq!(app.chat.paused_queued_prompt_count(), 1);
        assert!(matches!(
            app.chat.handle_key(crossterm::event::KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "wait for reconciliation"
        ));
    }

    #[tokio::test]
    async fn failed_model_reconciliation_becomes_explicit_terminal_pause() {
        use crate::shell::client::SessionConfigResponse;

        let mut app = offline_app();
        let current = AgentSessionId(uuid::Uuid::from_u128(511));
        app.session_id = Some(current);
        app.model_config_generation = 1;
        app.model_override = Some("openai-codex/gpt-5.6-terra".into());
        let queue_pause_generation = app.chat.pause_queued_prompts_for_model();
        app.chat
            .seed_queued_prompt_for_test("requires explicit recovery");
        app.pending_model_pin = Some(PendingModelPin {
            session_id: Some(current),
            model: "openai-codex/gpt-5.6-terra".into(),
            generation: 1,
            queue_pause_generation,
        });
        app.model_config_task = Some(ModelConfigTask {
            session_id: current,
            generation: 1,
            kind: ModelConfigTaskKind::Load,
            queue_pause_generation: None,
            handle: tokio::spawn(async {}),
        });

        app.dispatch(Action::SessionModelResolved {
            session_id: current,
            generation: 1,
            requested: None,
            result: Ok(SessionConfigResponse {
                session_id: current,
                model: "openai-codex/gpt-5.6-sol".into(),
                config_revision: 0,
            }),
        });

        assert!(app.pending_model_pin.is_none());
        assert_eq!(
            app.model_override.as_deref(),
            Some("openai-codex/gpt-5.6-sol")
        );
        assert!(app.chat.release_recovered_queued_prompt().is_none());
        assert_eq!(app.chat.paused_queued_prompt_count(), 1);
        assert!(matches!(
            app.chat.handle_key(crossterm::event::KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "requires explicit recovery"
        ));
    }

    #[tokio::test]
    async fn matching_fenced_snapshot_independently_retires_model_pin() {
        let mut app = offline_app();
        let current = AgentSessionId(uuid::Uuid::from_u128(509));
        app.session_id = Some(current);
        app.session_binding_generation = 3;
        app.model_config_generation = 1;
        app.model_override = Some("openai-codex/gpt-5.6-terra".into());
        let queue_pause_generation = app.chat.pause_queued_prompts_for_model();
        app.chat
            .seed_queued_prompt_for_test("run after snapshot authority");
        app.pending_model_pin = Some(PendingModelPin {
            session_id: Some(current),
            model: "openai-codex/gpt-5.6-terra".into(),
            generation: 1,
            queue_pause_generation,
        });
        app.model_config_task = Some(ModelConfigTask {
            session_id: current,
            generation: 1,
            kind: ModelConfigTaskKind::Save,
            queue_pause_generation: Some(queue_pause_generation),
            handle: tokio::spawn(async {}),
        });
        let snapshot = ocean_core::SessionSyncSnapshot {
            session_id: current.0,
            model: "openai-codex/gpt-5.6-terra".into(),
            provider: "openai-codex".into(),
            config_revision: 4,
            transcript: Vec::new(),
            truncated_messages: 0,
            truncated_text_bytes: 0,
        };
        let fence = ocean_core::SessionEventFence {
            event_id: Some(uuid::Uuid::new_v4()),
        };

        let (installed, follow_up) =
            app.install_synchronized_session(current, 3, &snapshot, &fence, None, true);

        assert!(installed);
        assert!(app.pending_model_pin.is_none());
        assert!(app.model_config_task.is_none());
        assert!(matches!(
            follow_up,
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "run after snapshot authority"
        ));
        if let Some(task) = app.stream_task.take() {
            task.abort();
        }
    }

    #[tokio::test]
    async fn newer_config_event_beats_delayed_model_response_and_keeps_queue_paused() {
        use crate::shell::client::SessionConfigResponse;

        let mut app = offline_app();
        let current = AgentSessionId(uuid::Uuid::from_u128(507));
        app.session_id = Some(current);
        app.model_config_generation = 1;
        app.model_override = Some("deepseek/deepseek-v4-flash".into());
        let queue_pause_generation = app.chat.pause_queued_prompts_for_model();
        app.chat.seed_queued_prompt_for_test("do not run stale");
        app.pending_model_pin = Some(PendingModelPin {
            session_id: Some(current),
            model: "deepseek/deepseek-v4-flash".into(),
            generation: 1,
            queue_pause_generation,
        });
        app.model_config_task = Some(ModelConfigTask {
            session_id: current,
            generation: 1,
            kind: ModelConfigTaskKind::Save,
            queue_pause_generation: Some(queue_pause_generation),
            handle: tokio::spawn(async {}),
        });

        for (model, provider, config_revision) in [
            ("deepseek/deepseek-v4-flash", "deepseek", 4),
            ("openai-codex/gpt-5.6-sol", "openai-codex", 5),
        ] {
            app.dispatch(Action::AgentEvent(Box::new(
                AgentTurnEvent::SessionConfigChanged {
                    session_id: current,
                    model: model.into(),
                    provider: provider.into(),
                    config_revision,
                },
            )));
        }
        let finalize = app
            .actions_rx
            .try_recv()
            .expect("matching A event queues finalization behind B");
        assert!(matches!(finalize, Action::FinalizeObservedModelPin { .. }));
        app.dispatch(finalize);
        app.dispatch(Action::SessionModelResolved {
            session_id: current,
            generation: 1,
            requested: Some("deepseek/deepseek-v4-flash".into()),
            result: Ok(SessionConfigResponse {
                session_id: current,
                model: "deepseek/deepseek-v4-flash".into(),
                config_revision: 4,
            }),
        });

        assert!(app.pending_model_pin.is_none());
        assert_eq!(app.model_config_revision, Some(5));
        assert_eq!(
            app.authoritative_model.as_deref(),
            Some("openai-codex/gpt-5.6-sol")
        );
        assert_eq!(
            app.model_override.as_deref(),
            Some("openai-codex/gpt-5.6-sol")
        );
        assert_eq!(app.chat.paused_queued_prompt_count(), 1);
        assert!(!app.chat.is_busy());
        assert!(app.status.contains("superseded"));
        assert!(matches!(
            app.chat.handle_key(crossterm::event::KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "do not run stale"
        ));
    }

    #[tokio::test]
    async fn delayed_same_model_event_cannot_retire_newer_generation() {
        use crate::shell::client::SessionConfigResponse;

        let mut app = offline_app();
        let current = AgentSessionId(uuid::Uuid::from_u128(513));
        app.session_id = Some(current);
        app.model_config_generation = 3;
        app.model_override = Some("deepseek/deepseek-v4-flash".into());
        let queue_pause_generation = app.chat.pause_queued_prompts_for_model();
        app.chat
            .seed_queued_prompt_for_test("wait for generation three");
        app.pending_model_pin = Some(PendingModelPin {
            session_id: Some(current),
            model: "deepseek/deepseek-v4-flash".into(),
            generation: 3,
            queue_pause_generation,
        });
        app.model_config_task = Some(ModelConfigTask {
            session_id: current,
            generation: 2,
            kind: ModelConfigTaskKind::Save,
            queue_pause_generation: Some(queue_pause_generation),
            handle: tokio::spawn(async {}),
        });

        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::SessionConfigChanged {
                session_id: current,
                model: "deepseek/deepseek-v4-flash".into(),
                provider: "deepseek".into(),
                config_revision: 1,
            },
        )));
        assert_eq!(
            app.pending_model_pin.as_ref().map(|pin| pin.generation),
            Some(3)
        );
        assert_eq!(
            app.model_config_task.as_ref().map(|task| task.generation),
            Some(2)
        );
        assert_eq!(app.chat.paused_queued_prompt_count(), 1);

        app.dispatch(Action::SessionModelResolved {
            session_id: current,
            generation: 2,
            requested: Some("openai-codex/gpt-5.6-sol".into()),
            result: Ok(SessionConfigResponse {
                session_id: current,
                model: "openai-codex/gpt-5.6-sol".into(),
                config_revision: 2,
            }),
        });
        assert_eq!(
            app.model_config_task.as_ref().map(|task| task.generation),
            Some(3),
            "the latest A selection must still receive its own serialized save"
        );
        app.abort_model_config_task();
    }

    #[tokio::test]
    async fn rapid_model_picks_serialize_already_admitted_patch_requests() {
        let mut app = offline_app();
        let current = AgentSessionId(uuid::Uuid::from_u128(503));
        app.session_id = Some(current);

        app.dispatch(Action::SetModel("deepseek/deepseek-v4-flash".into()));
        let first_generation = app
            .model_config_task
            .as_ref()
            .expect("first save task")
            .generation;
        app.dispatch(Action::SetModel("openai-codex/gpt-5.6-sol".into()));

        let task = app
            .model_config_task
            .as_ref()
            .expect("serialized save task");
        assert_eq!(task.generation, first_generation);
        assert_eq!(task.kind, ModelConfigTaskKind::Save);
        assert_eq!(
            app.pending_model_for_session(current),
            Some("openai-codex/gpt-5.6-sol")
        );
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::SessionConfigChanged {
                session_id: current,
                model: "deepseek/deepseek-v4-flash".into(),
                provider: "deepseek".into(),
                config_revision: 1,
            },
        )));
        assert_eq!(
            app.model_override.as_deref(),
            Some("openai-codex/gpt-5.6-sol"),
            "older save event cannot overwrite the newer local intent"
        );
        app.abort_model_config_task();
    }

    #[tokio::test]
    async fn stale_model_save_completion_starts_only_the_latest_pin() {
        use crate::shell::client::SessionConfigResponse;

        let mut app = offline_app();
        let current = AgentSessionId(uuid::Uuid::from_u128(505));
        app.session_id = Some(current);
        app.model_config_generation = 2;
        app.model_override = Some("openai-codex/gpt-5.6-sol".into());
        app.pending_model_pin = Some(PendingModelPin {
            session_id: Some(current),
            model: "openai-codex/gpt-5.6-sol".into(),
            generation: 2,
            queue_pause_generation: 11,
        });
        app.model_config_task = Some(ModelConfigTask {
            session_id: current,
            generation: 1,
            kind: ModelConfigTaskKind::Save,
            queue_pause_generation: Some(10),
            handle: tokio::spawn(async {}),
        });

        app.dispatch(Action::SessionModelResolved {
            session_id: current,
            generation: 1,
            requested: Some("deepseek/deepseek-v4-flash".into()),
            result: Ok(SessionConfigResponse {
                session_id: current,
                model: "deepseek/deepseek-v4-flash".into(),
                config_revision: 1,
            }),
        });

        let task = app.model_config_task.as_ref().expect("latest save starts");
        assert_eq!(task.generation, 2);
        assert_eq!(task.kind, ModelConfigTaskKind::Save);
        assert_eq!(task.queue_pause_generation, Some(11));
        assert_eq!(
            app.model_override.as_deref(),
            Some("openai-codex/gpt-5.6-sol")
        );
        app.abort_model_config_task();
    }

    #[tokio::test]
    async fn steer_before_session_bind_falls_back_to_queue() {
        let mut app = offline_app();
        app.chat.seed_pending_submission_for_test(1);
        assert!(app.session_id.is_none());
        app.dispatch(Action::Steer {
            text: "focus on tests".into(),
        });
        assert_eq!(app.status, "steer unavailable · queued for after the turn");
        assert!(app.chat.is_busy());
    }

    #[tokio::test]
    async fn steer_finished_applies_only_to_the_bound_session_generation() {
        let mut app = offline_app();
        app.chat.seed_pending_submission_for_test(1);
        let bound = AgentSessionId::new_v4();
        app.session_id = Some(bound);
        let generation = app.session_binding_generation;
        let turn_generation = app.chat.steer_turn_generation();

        app.dispatch(Action::SteerFinished {
            session_id: AgentSessionId::new_v4(),
            binding_generation: generation,
            turn_generation,
            text: "other session".into(),
            result: Ok("st-1".into()),
        });
        assert!(
            app.status.is_empty(),
            "stale steer touched status: {}",
            app.status
        );

        app.dispatch(Action::SteerFinished {
            session_id: bound,
            binding_generation: generation.wrapping_add(1),
            turn_generation,
            text: "old binding".into(),
            result: Err(SteerError::Full),
        });
        assert!(
            app.status.is_empty(),
            "stale steer touched status: {}",
            app.status
        );

        app.dispatch(Action::SteerFinished {
            session_id: bound,
            binding_generation: generation,
            turn_generation,
            text: "focus".into(),
            result: Ok("st-2".into()),
        });
        assert_eq!(app.status, "steering sent");

        app.dispatch(Action::SteerFinished {
            session_id: bound,
            binding_generation: generation,
            turn_generation,
            text: "focus again".into(),
            result: Err(SteerError::Unsupported),
        });
        assert_eq!(app.status, "steer unavailable · queued for after the turn");
    }

    mod late_answer;
    mod steering_delivered;

    #[tokio::test]
    async fn failed_first_session_mint_abandons_unbound_model_barrier_and_restores_root() {
        let mut app = offline_app();
        for ch in "root".chars() {
            let _ = app.chat.handle_key(crossterm::event::KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            ));
        }
        let Some(Action::SubmitPrompt { submission_id, .. }) = app.chat.handle_key(
            crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        ) else {
            panic!("expected first root submission");
        };
        app.dispatch(Action::SetModel("openai-codex/gpt-5.6-terra".into()));
        app.chat.seed_queued_prompt_for_test("follow-up");
        assert!(app.pending_model_pin.is_some());

        app.dispatch(Action::TurnSendFailed {
            submission_id,
            prompt: "root".into(),
            err: "session: connect failed".into(),
        });

        assert!(app.pending_model_pin.is_none());
        assert!(matches!(
            app.chat.handle_key(crossterm::event::KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "root"
        ));
    }

    #[tokio::test]
    async fn model_pick_during_first_session_creation_pins_after_bind() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(504));
        app.chat.adopt_active_turn();

        app.dispatch(Action::SetModel("openai-codex/gpt-5.6-sol".into()));
        let queue_pause_generation = app
            .pending_model_pin
            .as_ref()
            .expect("pending first-session model")
            .queue_pause_generation;
        assert_eq!(
            app.pending_model_pin,
            Some(PendingModelPin {
                session_id: None,
                model: "openai-codex/gpt-5.6-sol".into(),
                generation: 1,
                queue_pause_generation,
            })
        );

        app.bind_session(session_id);

        assert_eq!(
            app.pending_model_for_session(session_id),
            Some("openai-codex/gpt-5.6-sol")
        );
        let task = app.model_config_task.as_ref().expect("post-bind model pin");
        assert_eq!(task.session_id, session_id);
        assert_eq!(task.kind, ModelConfigTaskKind::Save);
        app.abort_model_config_task();
        if let Some(task) = app.stream_task.take() {
            task.abort();
        }
    }

    #[test]
    fn compact_rejects_unbound_and_active_sessions_without_spawning() {
        let mut app = offline_app();
        while app.actions_rx.try_recv().is_ok() {}

        app.dispatch(Action::CompactSession);
        assert!(app.status.contains("start or resume"));
        assert_eq!(app.compacting_session, None);
        assert!(matches!(
            app.actions_rx.try_recv(),
            Err(TryRecvError::Empty)
        ));

        app.session_id = Some(AgentSessionId(uuid::Uuid::from_u128(41)));
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(42)),
            session_id: app.session_id.unwrap(),
            model: Some("test-model".into()),
        })));
        app.dispatch(Action::CompactSession);
        assert!(app.status.contains("active turn"));
        assert_eq!(app.compacting_session, None);
        assert!(matches!(
            app.actions_rx.try_recv(),
            Err(TryRecvError::Empty)
        ));
    }

    fn synchronized_snapshot(
        session_id: AgentSessionId,
        text: &str,
    ) -> ocean_core::SessionSyncSnapshot {
        ocean_core::SessionSyncSnapshot {
            session_id: session_id.0,
            model: "test-model".into(),
            provider: "fake".into(),
            config_revision: 0,
            transcript: vec![ocean_core::SessionTranscriptEntry {
                role: "assistant".into(),
                timestamp_ms: None,
                text: text.into(),
                images: Vec::new(),
                tool_call_id: None,
                tool_name: None,
                is_error: None,
                call: None,
            }],
            truncated_messages: 0,
            truncated_text_bytes: 0,
        }
    }

    fn synchronized_fence(index: u128) -> ocean_core::SessionEventFence {
        ocean_core::SessionEventFence {
            event_id: Some(uuid::Uuid::from_u128(index)),
        }
    }

    fn compact_success(
        session_id: AgentSessionId,
        text: &str,
        elided_messages: u64,
        fence_index: u128,
    ) -> ocean_core::CompactResponse {
        ocean_core::CompactResponse {
            ok: true,
            session_id: session_id.0,
            elided_messages,
            wall_ms: 87,
            stderr: String::new(),
            sync: Some(synchronized_snapshot(session_id, text)),
            fence: Some(synchronized_fence(fence_index)),
        }
    }

    fn sync_success(
        session_id: AgentSessionId,
        text: &str,
        fence_index: u128,
    ) -> ocean_core::SessionSyncResponse {
        ocean_core::SessionSyncResponse {
            ok: true,
            session_id: session_id.0,
            snapshot: Some(synchronized_snapshot(session_id, text)),
            fence: Some(synchronized_fence(fence_index)),
            window: None,
            error: None,
        }
    }

    fn test_image(label: &str) -> ocean_agent_sdk::TurnImage {
        ocean_agent_sdk::TurnImage {
            mime_type: "image/png".into(),
            data: label.into(),
        }
    }

    #[tokio::test]
    async fn submitted_images_restore_only_for_definite_rejections() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(590));
        app.session_id = Some(session_id);
        app.session_binding_generation = 4;

        app.pending_images.push(test_image("busy"));
        let staged = app
            .stage_pending_images_for_submit()
            .expect("staged busy image");
        assert_eq!(staged[0].data, "busy");
        assert!(app.pending_images.is_empty());
        assert_eq!(app.in_flight_images.len(), 1);
        app.chat.seed_pending_submission_for_test(1);
        app.dispatch(Action::TurnSessionBusy {
            submission_id: 1,
            session_id,
            binding_generation: 4,
            prompt: "with image".into(),
        });
        assert_eq!(app.pending_images.len(), 1, "busy rejection restores image");
        assert!(app.in_flight_images.is_empty());

        let _ = app.stage_pending_images_for_submit();
        app.chat.seed_pending_submission_for_test(2);
        app.dispatch(Action::TurnSendFailed {
            submission_id: 2,
            prompt: "retry image".into(),
            err: "daemon unavailable".into(),
        });
        assert_eq!(
            app.pending_images.len(),
            1,
            "definitely-unsent rejection restores image"
        );

        let _ = app.stage_pending_images_for_submit();
        app.chat.seed_pending_submission_for_test(3);
        app.dispatch(Action::TurnAccepted {
            submission_id: 3,
            turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(591)),
        });
        assert!(app.pending_images.is_empty());
        assert!(
            app.in_flight_images.is_empty(),
            "accepted image is consumed"
        );

        app.chat.load_history(Vec::new());
        app.pending_images.push(test_image("unknown"));
        let _ = app.stage_pending_images_for_submit();
        app.chat.seed_pending_submission_for_test(4);
        app.dispatch(Action::TurnOutcomeUnknown {
            submission_id: 4,
            session_id,
            err: "acknowledgement lost".into(),
        });
        assert!(app.pending_images.is_empty());
        assert!(
            app.in_flight_images.is_empty(),
            "unknown outcome must not offer an unsafe image replay"
        );
        assert!(
            app.chat.is_busy(),
            "unknown acknowledgement keeps input locked until fenced sync"
        );
        assert_eq!(
            app.session_activity_probe_generation, 2,
            "busy rejection and unknown acknowledgement each schedule reconciliation"
        );
        assert!(app.sessions_with_unknown_turn_outcome.contains(&session_id));
    }

    #[tokio::test]
    async fn first_turn_unknown_after_session_mint_probes_the_new_binding() {
        let mut app = offline_app();
        let minted = AgentSessionId(uuid::Uuid::from_u128(5901));
        app.chat.seed_pending_submission_for_test(43);
        let submit_binding_generation = app.session_binding_generation;

        // The mint result binds the session before the independent turn POST
        // acknowledgement resolves, advancing the generation captured above.
        app.dispatch(Action::SessionBound(minted));
        assert_ne!(
            app.session_binding_generation, submit_binding_generation,
            "session mint advances the binding identity"
        );
        app.dispatch(Action::TurnOutcomeUnknown {
            submission_id: 43,
            session_id: minted,
            err: "minted turn acknowledgement lost".into(),
        });

        assert!(app.sessions_with_unknown_turn_outcome.contains(&minted));
        assert!(app.chat.is_busy());
        assert_eq!(
            app.session_activity_probe_generation, 1,
            "unknown first turn must reconcile against the current minted binding"
        );
    }

    #[tokio::test]
    async fn late_unknown_after_session_switch_marks_the_origin_session() {
        let mut app = offline_app();
        let origin = AgentSessionId(uuid::Uuid::from_u128(592));
        let other = AgentSessionId(uuid::Uuid::from_u128(593));
        app.session_id = Some(origin);
        app.session_binding_generation = 7;
        app.chat.seed_pending_submission_for_test(44);

        // A session switch replaces history before the independent POST future
        // reports its lost acknowledgement, clearing the local submission tag.
        app.chat.load_history(Vec::new());
        app.session_id = Some(other);
        app.session_binding_generation = 8;
        app.dispatch(Action::TurnOutcomeUnknown {
            submission_id: 44,
            session_id: origin,
            err: "late acknowledgement close".into(),
        });

        assert!(app.sessions_with_unknown_turn_outcome.contains(&origin));
        assert!(
            !app.chat.is_busy(),
            "the unrelated current session stays idle"
        );

        app.bind_session_with(origin, true);
        assert!(
            app.chat.is_busy(),
            "returning to the origin session must restore the uncertainty latch"
        );
    }

    #[tokio::test]
    async fn unknown_turn_marker_survives_rebind_and_retries_until_fenced_sync() {
        let mut app = offline_app();
        let uncertain = AgentSessionId(uuid::Uuid::from_u128(595));
        let other = AgentSessionId(uuid::Uuid::from_u128(596));
        app.session_id = Some(uncertain);
        app.session_binding_generation = 1;
        app.sessions_with_unknown_turn_outcome.insert(uncertain);

        // History replacement clears local chat busy state. Rebinding the same
        // uncertain session must re-adopt the latch before input can submit.
        app.chat.load_history(Vec::new());
        app.bind_session_with(other, true);
        app.bind_session_with(uncertain, true);
        assert!(app.chat.is_busy());
        assert!(app.sessions_with_unknown_turn_outcome.contains(&uncertain));
        let first_probe = app.session_activity_probe_generation;

        app.dispatch(Action::SessionActivityProbeFinished {
            session_id: uncertain,
            binding_generation: app.session_binding_generation,
            probe_generation: first_probe,
            after_busy_rejection: false,
            active_was_observed: true,
            result: Err(crate::shell::action::CompactFailure {
                message: "temporary sync transport failure".into(),
                transcript_may_have_changed: true,
            }),
        });
        assert_eq!(app.session_activity_probe_generation, first_probe + 1);
        assert!(app.sessions_with_unknown_turn_outcome.contains(&uncertain));

        app.dispatch(Action::SessionActivityProbeFinished {
            session_id: uncertain,
            binding_generation: app.session_binding_generation,
            probe_generation: first_probe + 1,
            after_busy_rejection: false,
            active_was_observed: true,
            result: Ok(sync_success(uncertain, "reconciled", 597)),
        });
        assert!(!app.chat.is_busy());
        assert!(!app.sessions_with_unknown_turn_outcome.contains(&uncertain));
    }

    #[tokio::test]
    async fn resume_activity_probe_latches_busy_and_snapshot_clears_it() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(600));
        app.session_id = Some(session_id);
        app.session_binding_generation = 9;
        app.session_activity_probe_generation = 3;

        app.dispatch(Action::SessionActivityProbeFinished {
            session_id,
            binding_generation: 9,
            probe_generation: 3,
            after_busy_rejection: false,
            active_was_observed: false,
            result: Err(crate::shell::action::CompactFailure {
                message: "session has an active operation; try again shortly".into(),
                transcript_may_have_changed: true,
            }),
        });
        assert!(app.chat.is_busy(), "active resume must lock the composer");
        assert!(app.status.contains("still working"));

        assert_eq!(app.session_activity_probe_generation, 4);
        app.dispatch(Action::SessionActivityProbeFinished {
            session_id,
            binding_generation: 9,
            probe_generation: 4,
            after_busy_rejection: true,
            active_was_observed: true,
            result: Ok(sync_success(session_id, "finished while resuming", 601)),
        });
        assert!(
            !app.chat.is_busy(),
            "authoritative post-turn snapshot must unlock the composer"
        );
        assert!(app.status.contains("session ready"));
    }

    #[test]
    fn bound_turn_finished_resolves_unknown_turn_marker() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(598));
        app.session_id = Some(session_id);
        app.session_binding_generation = 3;
        app.stream_generation = 4;
        app.sessions_with_unknown_turn_outcome.insert(session_id);
        app.chat.adopt_active_turn();

        app.dispatch(Action::BoundAgentEvent {
            session_id,
            binding_generation: 3,
            stream_generation: 4,
            event: Box::new(AgentTurnEvent::TurnFinished {
                session_id,
                turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(599)),
                status: ocean_agent_sdk::AgentTurnStatus::Completed,
                error: None,
                stop_reason: None,
                model_rounds: None,
                wall_ms: None,
                output_tokens: None,
                input_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: None,
                tokens_per_second: None,
                context_usage: None,
            }),
        });

        assert!(!app.sessions_with_unknown_turn_outcome.contains(&session_id));
        assert!(!app.chat.is_busy());
    }

    #[tokio::test]
    async fn observed_activity_keeps_polling_after_stream_finish_and_probe_blip() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(602));
        app.session_id = Some(session_id);
        app.session_binding_generation = 10;
        app.session_activity_probe_generation = 5;
        app.chat.adopt_active_turn();
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnFinished {
            session_id,
            turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(603)),
            status: ocean_agent_sdk::AgentTurnStatus::Completed,
            error: None,
            stop_reason: None,
            model_rounds: None,
            wall_ms: None,
            output_tokens: None,
            input_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: None,
            tokens_per_second: None,
            context_usage: None,
        })));
        assert!(!app.chat.is_busy());

        app.dispatch(Action::SessionActivityProbeFinished {
            session_id,
            binding_generation: 10,
            probe_generation: 5,
            after_busy_rejection: false,
            active_was_observed: true,
            result: Err(crate::shell::action::CompactFailure {
                message: "temporary sync transport failure".into(),
                transcript_may_have_changed: true,
            }),
        });

        assert_eq!(
            app.session_activity_probe_generation, 6,
            "authoritatively observed activity must keep polling to a fence"
        );
    }

    #[test]
    fn stale_or_compaction_racing_activity_probe_cannot_replace_history() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(605));
        app.session_id = Some(session_id);
        app.session_binding_generation = 12;
        app.session_activity_probe_generation = 8;
        app.chat
            .load_history(vec![crate::shell::sessions::HistoryMsg {
                role: "assistant".into(),
                text: "current history".into(),
            }]);

        app.dispatch(Action::SessionActivityProbeFinished {
            session_id,
            binding_generation: 12,
            probe_generation: 7,
            after_busy_rejection: false,
            active_was_observed: false,
            result: Ok(sync_success(session_id, "stale probe", 606)),
        });
        assert_eq!(
            app.chat.last_reply_for_test().as_deref(),
            Some("current history")
        );

        app.sessions_requiring_sync.insert(session_id);
        app.dispatch(Action::SessionActivityProbeFinished {
            session_id,
            binding_generation: 12,
            probe_generation: 8,
            after_busy_rejection: false,
            active_was_observed: false,
            result: Ok(sync_success(session_id, "raced compact", 607)),
        });
        assert_eq!(
            app.chat.last_reply_for_test().as_deref(),
            Some("current history")
        );
        assert!(app.sessions_requiring_sync.contains(&session_id));
    }

    #[test]
    fn stale_resume_activity_probe_cannot_latch_a_rebound_session() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(610));
        app.session_id = Some(session_id);
        app.session_binding_generation = 12;
        app.session_activity_probe_generation = 6;

        app.dispatch(Action::SessionActivityProbeFinished {
            session_id,
            binding_generation: 11,
            probe_generation: 6,
            after_busy_rejection: false,
            active_was_observed: false,
            result: Err(crate::shell::action::CompactFailure {
                message: "session has an active operation; try again shortly".into(),
                transcript_may_have_changed: true,
            }),
        });

        assert!(!app.chat.is_busy());
    }

    fn arm_compact(app: &mut App, session_id: AgentSessionId) -> (u64, u64) {
        app.session_id = Some(session_id);
        app.session_binding_generation = app.session_binding_generation.wrapping_add(1);
        app.sessions_requiring_sync.insert(session_id);
        app.compacting_session = Some(session_id);
        app.compact_request_in_flight = true;
        app.compact_invalidation_pending = false;
        app.compact_binding_generation = app.session_binding_generation;
        app.compact_operation_generation = app.compact_operation_generation.wrapping_add(1);
        (
            app.compact_binding_generation,
            app.compact_operation_generation,
        )
    }

    #[tokio::test]
    async fn compact_completion_installs_snapshot_fence_and_reports_success_or_noop() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(51));
        let (binding_generation, operation_generation) = arm_compact(&mut app, session_id);
        let original_stream_generation = app.stream_generation;

        app.dispatch(Action::CompactFinished {
            session_id,
            binding_generation,
            operation_generation,
            result: Ok(compact_success(
                session_id,
                "authoritative compacted summary",
                12,
                5001,
            )),
        });
        assert_eq!(app.compacting_session, None);
        assert!(app.stream_generation > original_stream_generation);
        assert!(app.stream_task.is_some());
        assert_eq!(
            app.chat.last_reply_for_test().as_deref(),
            Some("authoritative compacted summary")
        );
        assert!(app.status.contains("12 messages summarized"));

        let (binding_generation, operation_generation) = arm_compact(&mut app, session_id);
        app.dispatch(Action::CompactFinished {
            session_id,
            binding_generation,
            operation_generation,
            result: Ok(compact_success(
                session_id,
                "unchanged recent context",
                0,
                5002,
            )),
        });
        assert_eq!(app.compacting_session, None);
        assert_eq!(
            app.chat.last_reply_for_test().as_deref(),
            Some("unchanged recent context")
        );
        assert!(app.status.contains("nothing to compact"));

        let (binding_generation, operation_generation) = arm_compact(&mut app, session_id);
        app.dispatch(Action::CompactFinished {
            session_id,
            binding_generation,
            operation_generation,
            result: Err(crate::shell::action::CompactFailure {
                message: "provider deadline elapsed".into(),
                transcript_may_have_changed: false,
            }),
        });
        assert_eq!(app.compacting_session, None);
        assert!(
            app.status.contains("timed out") || app.status.contains("deadline"),
            "provider/timeout errors stay visible: {}",
            app.status
        );

        let (binding_generation, operation_generation) = arm_compact(&mut app, session_id);
        app.dispatch(Action::CompactFinished {
            session_id,
            binding_generation,
            operation_generation,
            result: Err(crate::shell::action::CompactFailure {
                message: "compacted, but response was lost".into(),
                transcript_may_have_changed: true,
            }),
        });
        assert_eq!(app.compacting_session, Some(session_id));
        assert!(app.compact_refresh_required);
        assert!(app.status.contains("run /compact"));

        app.compact_refresh_required = false;
        app.dispatch(Action::CompactReloadFinished {
            session_id,
            binding_generation,
            operation_generation,
            result: Ok(sync_success(
                session_id,
                "recovered authoritative context",
                5003,
            )),
        });
        assert_eq!(app.compacting_session, None);
        assert!(!app.compact_refresh_required);
        assert_eq!(
            app.chat.last_reply_for_test().as_deref(),
            Some("recovered authoritative context")
        );
    }

    #[tokio::test]
    async fn compact_self_invalidation_defers_sync_until_post_response() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(53));
        let (binding_generation, operation_generation) = arm_compact(&mut app, session_id);
        let stream_generation = app.stream_generation;

        app.dispatch(Action::BoundAgentEvent {
            session_id,
            binding_generation,
            stream_generation,
            event: Box::new(AgentTurnEvent::Extension {
                extension: "ocean.session_changed".into(),
                payload: serde_json::json!({}),
                scope: Some(session_id),
            }),
        });
        assert!(app.compact_request_in_flight);
        assert!(app.compact_invalidation_pending);
        assert_eq!(app.compact_operation_generation, operation_generation);

        app.dispatch(Action::CompactFinished {
            session_id,
            binding_generation,
            operation_generation,
            result: Ok(ocean_core::CompactResponse {
                stderr: "Hook `keep` for PreCompact failed: it did not start".into(),
                ..compact_success(session_id, "compacted before follow-up sync", 4, 5007)
            }),
        });

        assert_eq!(
            app.chat.last_reply_for_test().as_deref(),
            Some("compacted before follow-up sync")
        );
        assert_eq!(app.compacting_session, Some(session_id));
        assert!(!app.compact_request_in_flight);
        assert!(app.sessions_requiring_sync.contains(&session_id));
        assert!(app.compact_operation_generation > operation_generation);

        let sync_operation = app.compact_operation_generation;
        app.dispatch(Action::CompactReloadFinished {
            session_id,
            binding_generation,
            operation_generation: sync_operation,
            result: Ok(sync_success(session_id, "post-compact authority", 5008)),
        });
        assert_eq!(app.compacting_session, None);
        // The follow-up sync does not take it away.
        assert_eq!(
            app.chat.last_line_for_test(),
            Some("Hook `keep` for PreCompact failed: it did not start")
        );
        assert!(!app.sessions_requiring_sync.contains(&session_id));
        assert_eq!(
            app.chat.last_reply_for_test().as_deref(),
            Some("post-compact authority")
        );
    }

    #[tokio::test]
    async fn compact_completion_clears_pre_fence_busy_and_restarts_after_fence() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(56));
        let (binding_generation, operation_generation) = arm_compact(&mut app, session_id);
        let old_stream_generation = app.stream_generation;
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(57)),
            session_id,
            model: Some("test-model".into()),
        })));

        app.dispatch(Action::CompactFinished {
            session_id,
            binding_generation,
            operation_generation,
            result: Ok(compact_success(
                session_id,
                "snapshot before active turn",
                8,
                5004,
            )),
        });

        assert!(!app.chat.is_busy());
        assert_eq!(app.compacting_session, None);
        assert!(!app.compact_refresh_required);
        assert!(app.stream_generation > old_stream_generation);
        assert_eq!(
            app.chat.last_reply_for_test().as_deref(),
            Some("snapshot before active turn")
        );
        app.dispatch(Action::BoundAgentEvent {
            session_id,
            binding_generation,
            stream_generation: app.stream_generation,
            event: Box::new(AgentTurnEvent::TurnStarted {
                turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(58)),
                session_id,
                model: Some("post-fence-model".into()),
            }),
        });
        assert!(app.chat.is_busy(), "post-fence replay re-establishes busy");
    }

    fn project_compat_command_test_catalog(root: &str) -> ocean_agent_sdk::ProjectCommandCatalog {
        ocean_agent_sdk::ProjectCommandCatalog {
            root: root.into(),
            commands: vec![ocean_agent_sdk::ProjectCommandEntry {
                name: "/review".into(),
                source: "Claude .claude/commands/review.md".into(),
                description: "Review".into(),
            }],
            diagnostics: Vec::new(),
        }
    }

    #[test]
    fn project_compat_command_catalog_refreshes_after_daemon_startup_or_recovery() {
        let mut app = offline_app();
        let generation = app.project_commands_generation;
        app.dispatch(Action::HealthRecovered(HealthSource::Daemon));
        assert_eq!(app.project_commands_generation, generation + 1);
        app.dispatch(Action::HealthRecovered(HealthSource::Sse));
        assert_eq!(app.project_commands_generation, generation + 1);
    }

    #[tokio::test]
    async fn project_compat_command_catalog_response_is_workspace_and_generation_fenced() {
        use crossterm::event::KeyEvent;
        let mut app = offline_app();
        let workspace = app.workspace_root.clone();
        app.project_commands_generation = 3;
        for (response_workspace, generation) in
            [("/another/workspace".to_owned(), 3), (workspace.clone(), 2)]
        {
            app.dispatch(Action::ProjectCommandsLoaded {
                workspace: response_workspace,
                generation,
                catalog: project_compat_command_test_catalog("/stale"),
            });
        }
        for c in "/review".chars() {
            app.chat
                .handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert!(matches!(
            app.chat
                .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Action::Status(_))
        ));
        app.dispatch(Action::ProjectCommandsLoaded {
            workspace,
            generation: 3,
            catalog: project_compat_command_test_catalog("/current"),
        });
        let Some(Action::SubmitProjectCommand { intent, .. }) = app
            .chat
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected current catalog intent");
        };
        assert_eq!(intent.root, "/current");
    }

    #[tokio::test]
    async fn project_compat_command_palette_to_turn_http_preserves_intent() {
        use crate::shell::client::tests::{client_of, health};
        use crossterm::event::KeyEvent;
        let refused = ("400 Bad Request", serde_json::json!({}));
        let (client, daemon) = client_of(vec![health(5), Some(refused)]).await;
        let mut app = offline_app();
        app.client = client;
        app.session_id = Some(AgentSessionId(uuid::Uuid::from_u128(532)));
        app.chat
            .set_project_commands(project_compat_command_test_catalog("/bound/root"));
        for c in "/review a  b $ARGUMENTS".chars() {
            app.chat
                .handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let action = app
            .chat
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        app.dispatch(action);
        let (line, body) = daemon.await.unwrap().remove(1);
        assert_eq!(line, "post /v1/agent/turns http/1.1");
        assert_eq!(body["project_command"]["root"], "/bound/root");
        assert_eq!(body["project_command"]["name"], "/review");
        assert_eq!(body["project_command"]["arguments"], "a  b $ARGUMENTS");
        assert_eq!(body["prompt"], "/review a  b $ARGUMENTS");
    }

    #[tokio::test]
    async fn compact_completion_rejects_a_to_b_to_a_generation_alias() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(61));
        let (old_binding, old_operation) = arm_compact(&mut app, session_id);
        app.chat
            .load_history(vec![crate::shell::sessions::HistoryMsg {
                role: "assistant".into(),
                text: "current session".into(),
            }]);

        // Exercise the real A→B→A bind path while A's daemon operation can
        // still commit. Rebinding A must enter refresh-only hold automatically.
        let other = AgentSessionId(uuid::Uuid::from_u128(62));
        app.bind_session_with(other, true);
        app.bind_session_with(session_id, true);
        assert_eq!(app.compacting_session, Some(session_id));
        assert!(app.sessions_requiring_sync.contains(&session_id));
        assert_ne!(app.compact_binding_generation, old_binding);

        app.dispatch(Action::CompactFinished {
            session_id,
            binding_generation: old_binding,
            operation_generation: old_operation,
            result: Ok(compact_success(session_id, "stale session", 9, 5005)),
        });

        assert_eq!(app.compacting_session, Some(session_id));
        assert!(app.sessions_requiring_sync.contains(&session_id));
        app.dispatch(Action::CompactFinished {
            session_id,
            binding_generation: old_binding,
            operation_generation: old_operation,
            result: Err(crate::shell::action::CompactFailure {
                message: "old precommit rejection".into(),
                transcript_may_have_changed: false,
            }),
        });
        assert!(app.sessions_requiring_sync.contains(&session_id));
        assert_eq!(
            app.chat.last_reply_for_test().as_deref(),
            Some("current session")
        );
        app.dispatch(Action::SubmitPrompt {
            submission_id: 1,
            prompt: "must stay local".into(),
        });
        assert!(app.status.contains("synchronization"));
    }

    #[tokio::test]
    async fn superseded_stream_generation_cannot_apply_queued_same_session_event() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(71));
        app.session_id = Some(session_id);
        app.session_binding_generation = 4;
        app.stream_generation = 8;

        app.dispatch(Action::BoundAgentEvent {
            session_id,
            binding_generation: 4,
            stream_generation: 7,
            event: Box::new(AgentTurnEvent::TurnStarted {
                turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(72)),
                session_id,
                model: Some("stale-model".into()),
            }),
        });

        assert!(!app.chat.is_busy());
    }

    #[tokio::test]
    async fn session_changed_invalidates_derived_tray_and_enters_sync_hold() {
        let mut app = offline_app();
        app.show_tree = true;
        let session_id = AgentSessionId(uuid::Uuid::from_u128(75));
        let turn_id = ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(76));
        let call_id = ocean_agent_sdk::ToolCallId(uuid::Uuid::from_u128(77));
        app.dispatch(Action::SessionBound(session_id));
        let binding_generation = app.session_binding_generation;
        let stream_generation = app.stream_generation;
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            session_id,
            turn_id,
            model: None,
        })));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallStarted {
                session_id,
                turn_id,
                call: ocean_agent_sdk::ToolCall {
                    id: call_id.clone(),
                    name: "todo".into(),
                    args_json: serde_json::json!({"action":"add","text":"stale todo"}),
                },
                started_at_ms: None,
            },
        )));
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallFinished {
                session_id,
                turn_id,
                call_id,
                result: ocean_agent_sdk::ToolResult {
                    ok: true,
                    output: "1 [ ] stale todo\n".into(),
                    metadata_json: None,
                },
            },
        )));
        assert!(app.tray.is_visible());
        assert!(app.tray.has_todo_text_for_test("stale todo"));

        app.dispatch(Action::BoundAgentEvent {
            session_id,
            binding_generation,
            stream_generation,
            event: Box::new(AgentTurnEvent::Extension {
                extension: "ocean.session_changed".into(),
                payload: serde_json::json!({}),
                scope: Some(session_id),
            }),
        });

        assert!(!app.tray.has_todo_text_for_test("stale todo"));
        assert_eq!(app.compacting_session, Some(session_id));
        assert!(app.sessions_requiring_sync.contains(&session_id));
        assert!(app.stream_generation > stream_generation);
    }

    #[tokio::test]
    async fn replay_reset_enters_refresh_only_hold_and_sync_clears_stale_busy() {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(81));
        app.session_id = Some(session_id);
        app.session_binding_generation = 5;
        app.stream_generation = 9;
        app.model_override = Some("stale-local-model".into());
        app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(82)),
            session_id,
            model: Some("test-model".into()),
        })));
        assert!(app.chat.is_busy());

        app.dispatch(Action::BoundAgentReplayResetRequired {
            session_id,
            binding_generation: 5,
            stream_generation: 9,
        });
        assert_eq!(app.compacting_session, Some(session_id));
        assert!(!app.compact_refresh_required);
        assert!(app.status.contains("synchronizing"));
        assert!(app.stream_generation > 9);

        // An envelope already queued by the aborted stream is rejected now,
        // not only after the replacement sync finishes.
        app.dispatch(Action::BoundAgentEvent {
            session_id,
            binding_generation: 5,
            stream_generation: 9,
            event: Box::new(AgentTurnEvent::AssistantTextDelta {
                session_id,
                turn_id: ocean_agent_sdk::AgentTurnId(uuid::Uuid::from_u128(82)),
                delta: "stale".into(),
            }),
        });
        assert_ne!(app.chat.last_reply_for_test().as_deref(), Some("stale"));

        let operation_generation = app.compact_operation_generation;
        app.active_request_id = Some(uuid::Uuid::from_u128(83));
        app.dispatch(Action::CompactReloadFinished {
            session_id,
            binding_generation: 5,
            operation_generation,
            result: Ok(sync_success(session_id, "authoritative idle history", 5006)),
        });

        assert!(!app.chat.is_busy());
        assert_eq!(app.active_request_id, None);
        assert_eq!(app.compacting_session, None);
        assert_eq!(
            app.model_override.as_deref(),
            Some("test-model"),
            "fenced sync snapshot restores authoritative session model"
        );
        assert_eq!(
            app.chat.last_reply_for_test().as_deref(),
            Some("authoritative idle history")
        );
    }

    #[test]
    fn terminal_navigation_creates_and_unhides_the_dock() {
        // With the title button gone, `/terminal` (Nav::Terminal) is the
        // pointer-free path: it must create the PTY when absent and ALWAYS
        // unhide the dock — focusing an invisible pane strands the keyboard.
        let mut app = offline_app();
        app.show_term = false;
        app.dispatch(Action::Navigate(Nav::Terminal));
        assert!(app.show_term, "navigate must unhide the dock");
        assert!(app.focus == Focus::Term, "focus lands in the terminal");
    }

    #[test]
    fn redundant_workspace_pane_titles_are_not_rendered() {
        let mut app = offline_app();
        app.show_sessions = true;
        app.show_tree = true;
        app.dispatch(Action::Navigate(Nav::Terminal));
        let screen = render_app_to_string(&mut app, 120, 32);
        for title in ["SESSIONS", "FILES", "SESSION COMPONENT", "TERMINAL"] {
            assert!(
                !screen.contains(title),
                "obsolete pane title rendered: {title}"
            );
        }
    }

    #[test]
    fn login_done_triggers_welcome_refresh() {
        let mut app = offline_app();
        // Force the welcome line to something recognisable so we can detect
        // that the refresh happened.
        app.chat.welcome_provider_line = Some("before-login".into());
        app.dispatch(Action::LoginDone("claude login complete".into()));
        // After LoginDone, the welcome line is recomputed from live state.
        // It won't be "before-login" anymore.
        assert_ne!(
            app.chat.welcome_provider_line,
            Some("before-login".into()),
            "LoginDone must refresh the welcome provider line"
        );
    }

    #[test]
    fn applescript_string_wraps_plain_path_in_quotes() {
        assert_eq!(applescript_string("/tmp/a b"), "\"/tmp/a b\"");
    }

    #[test]
    fn applescript_string_escapes_double_quote() {
        assert_eq!(applescript_string("a\"b"), "\"a\\\"b\"");
    }

    #[test]
    fn applescript_string_escapes_backslash() {
        assert_eq!(applescript_string("a\\b"), "\"a\\\\b\"");
    }

    #[test]
    fn applescript_string_escapes_backslash_before_quote() {
        // Input `a\"b` must become `"a\\\"b"`: the backslash is doubled first,
        // so the quote's own escape backslash is not re-escaped.
        assert_eq!(applescript_string("a\\\"b"), "\"a\\\\\\\"b\"");
    }

    #[test]
    fn permission_mode_label_matches_permission_options_for_every_mode() {
        for (mode, expected) in [
            (PermissionMode::Manual, "Manually approve"),
            (PermissionMode::Automatic, "Automatically approve"),
            (PermissionMode::SkipAll, "Skip all approvals"),
        ] {
            assert_eq!(permission_mode_label(mode), expected);
            let option = PERMISSION_OPTIONS
                .iter()
                .find(|(candidate, _, _)| *candidate == mode)
                .expect("mode listed in PERMISSION_OPTIONS");
            assert_eq!(permission_mode_label(mode), option.1);
            assert_eq!(PERMISSION_OPTIONS[permission_mode_index(mode)].0, mode);
        }
    }

    async fn read_json_request(socket: &mut tokio::net::TcpStream) -> (String, serde_json::Value) {
        use tokio::io::AsyncReadExt;

        let mut bytes = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = tokio::time::timeout(Duration::from_secs(2), socket.read(&mut chunk))
                .await
                .expect("timed out reading confirm request")
                .expect("read confirm request");
            assert!(n > 0, "eof before confirm request completed");
            bytes.extend_from_slice(&chunk[..n]);
            let Some(boundary) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
                continue;
            };
            let headers = String::from_utf8_lossy(&bytes[..boundary]);
            let length: usize = headers
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|value| value.trim().parse().expect("content-length"))
                })
                .unwrap_or(0);
            if bytes.len() < boundary + 4 + length {
                continue;
            }
            let request_line = headers.lines().next().unwrap_or_default().to_string();
            let body = serde_json::from_slice(&bytes[boundary + 4..boundary + 4 + length])
                .expect("confirm request json");
            return (request_line, body);
        }
    }

    fn http_json(status_line: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    use crate::shell::action::ComponentAnswer;

    async fn next_action(app: &mut App) -> Action {
        tokio::time::timeout(Duration::from_secs(2), app.actions_rx.recv())
            .await
            .expect("timed out waiting for the app's next action")
            .expect("actions channel open")
    }

    /// The board's key for a refused message asks the daemon for that one message.
    #[tokio::test]
    async fn a_message_that_was_not_sent_is_settled_by_its_id() {
        use crate::shell::action::Settle;
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut app = offline_app();
        let base = format!("http://{}", listener.local_addr().unwrap());
        app.client = DaemonClient::new(&base).unwrap();
        app.board.begin("a room".into(), 1);
        for (settle, path) in [(Settle::Retry, "retry"), (Settle::Discard, "discard")] {
            app.dispatch(Action::BoardSettleUnsent {
                client_event_id: "client-1".into(),
                settle,
            });
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .expect("the daemon is asked")
                .unwrap();
            let (line, body) = read_json_request(&mut socket).await;
            assert_eq!(
                line,
                format!("POST /v1/rooms/persistent/a%20room/outbox/{path} HTTP/1.1")
            );
            assert_eq!(body, serde_json::json!({ "client_event_id": "client-1" }));
            let refusal = r#"{"ok": false, "error": "it was sent"}"#;
            socket
                .write_all(http_json("409 Conflict", refusal).as_bytes())
                .await
                .unwrap();
            assert!(matches!(
                next_action(&mut app).await,
                Action::Status(message) if message == "it was sent"
            ));
        }
    }

    /// Whatever the length of the room, `/board` asks three times and then follows
    /// it from the message that the board reaches.
    #[tokio::test]
    async fn a_board_opens_with_three_requests_and_follows_from_its_newest_message() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut board = ocean_board::Board::default();
        let card = ocean_board::CardEnvelope::new(
            "c1",
            ocean_board::CardOp::Create {
                title: "Ship it".into(),
                column: "next".into(),
            },
        )
        .encode()
        .unwrap();
        board.apply(ocean_board::BoardEvent {
            clock: ocean_board::EventClock::Pending(4),
            author_id: "ann",
            body: &card,
        });
        let answers = [
            serde_json::json!({
                "ok": true,
                "closed": false,
                "participants": [{ "id": "ann", "kind": "human", "display_name": "Ann" }],
                "transcript": [],
                "has_more": true,
            }),
            serde_json::json!({ "participant_id": "ann", "display_name": "Ann" }),
            serde_json::json!({ "ok": true, "board": board, "last_seq": 100_000 }),
        ];
        let server = tokio::spawn(async move {
            let mut asked = Vec::new();
            let mut answers = answers.iter();
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(socket.read_u8().await.unwrap());
                }
                let head = String::from_utf8(head).unwrap();
                asked.push(head.lines().next().unwrap().to_string());
                let Some(answer) = answers.next() else {
                    return asked;
                };
                socket
                    .write_all(http_json("200 OK", &answer.to_string()).as_bytes())
                    .await
                    .unwrap();
            }
        });

        let mut app = offline_app();
        app.client = DaemonClient::new(&format!("http://{address}")).unwrap();
        app.dispatch(Action::OpenBoard {
            room_key: Some("factory".into()),
        });
        let opened = next_action(&mut app).await;
        app.dispatch(opened);

        let screen = render_app_to_string(&mut app, 120, 40);
        assert!(screen.contains("Ship it"), "{screen}");
        let asked = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("the board follows its room")
            .unwrap();
        assert_eq!(
            asked,
            [
                "GET /v1/rooms/persistent/factory/snapshot?tail=true&limit=1 HTTP/1.1",
                "GET /v1/me HTTP/1.1",
                "GET /v1/rooms/persistent/factory/board HTTP/1.1",
                "GET /v1/rooms/persistent/factory/events?after_seq=100000 HTTP/1.1",
            ]
        );
    }

    #[tokio::test]
    async fn confirm_dispatch_posts_component_event_and_yields_ok() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind confirm server");
        let address = listener.local_addr().expect("confirm server address");
        let session_id = AgentSessionId(uuid::Uuid::from_u128(0x1744));
        let component_id = "cmp-confirm-1".to_string();
        let confirmed = true;

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept confirm");
            let captured = read_json_request(&mut socket).await;
            let body = r#"{"status":"delivered"}"#;
            socket
                .write_all(http_json("200 OK", body).as_bytes())
                .await
                .expect("write 200");
            captured
        });

        let mut app = offline_app();
        app.session_id = Some(session_id);
        app.client = DaemonClient::new(&format!("http://{address}")).expect("client");
        app.dispatch(Action::ComponentAnswer {
            component_id: component_id.clone(),
            answer: ComponentAnswer::Confirm(confirmed),
        });

        let (request_line, body) = server.await.expect("confirm server finished");
        assert_eq!(request_line, "POST /v1/component/event HTTP/1.1");
        assert_eq!(
            body,
            crate::shell::client::component_answer_event_body(
                session_id,
                &component_id,
                &ComponentAnswer::Confirm(confirmed)
            )
        );

        match next_action(&mut app).await {
            Action::ComponentAnswerResult {
                component_id: id,
                answer: got,
                result,
            } => {
                assert_eq!(id, component_id);
                assert_eq!(got, ComponentAnswer::Confirm(confirmed));
                assert_eq!(result, Ok(()));
            }
            other => panic!("expected ComponentAnswerResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn confirm_dispatch_http_500_yields_err_and_notice() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind confirm error server");
        let address = listener.local_addr().expect("confirm error server address");
        let session_id = AgentSessionId(uuid::Uuid::from_u128(0x1744_0500));
        let response_body = serde_json::json!({ "error": "registry lock poisoned" }).to_string();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept confirm");
            let _ = read_json_request(&mut socket).await;
            socket
                .write_all(http_json("500 Internal Server Error", &response_body).as_bytes())
                .await
                .expect("write 500");
        });

        let mut app = offline_app();
        app.session_id = Some(session_id);
        app.client = DaemonClient::new(&format!("http://{address}")).expect("client");
        app.dispatch(Action::ComponentAnswer {
            component_id: "cmp-confirm-500".into(),
            answer: ComponentAnswer::Confirm(false),
        });
        server.await.expect("confirm error server finished");

        let action = next_action(&mut app).await;
        match &action {
            Action::ComponentAnswerResult {
                result: Err(err), ..
            } => {
                assert!(err.contains("500"), "{err}");
            }
            other => panic!("expected Err ComponentAnswerResult, got {other:?}"),
        }
        app.dispatch(action);
        assert!(
            app.status.contains("confirm:"),
            "status missing confirm prefix: {}",
            app.status
        );
        assert!(
            app.status.contains("500"),
            "status missing 500: {}",
            app.status
        );
    }

    #[tokio::test]
    async fn confirm_answer_y_posts_event_and_settles_card() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind confirm answer server");
        let address = listener.local_addr().expect("confirm answer address");
        let session_id = AgentSessionId(uuid::Uuid::from_u128(0x1745));
        let component_id = "cmp-confirm-answer".to_string();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept confirm");
            let captured = read_json_request(&mut socket).await;
            socket
                .write_all(http_json("200 OK", r#"{"status":"delivered"}"#).as_bytes())
                .await
                .expect("write 200");
            captured
        });

        let mut app = offline_app();
        app.session_id = Some(session_id);
        app.client = DaemonClient::new(&format!("http://{address}")).expect("client");
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ComponentRender {
                session_id,
                component_id: component_id.clone(),
                kind: "confirm".into(),
                props: serde_json::json!({ "body": "land the branch" }),
                replace: true,
            },
        )));

        let action = app
            .chat
            .handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('y'),
                crossterm::event::KeyModifiers::NONE,
            ))
            .expect("Y answers the confirm");
        assert!(
            matches!(&action, Action::ComponentAnswer { component_id: id, answer: ComponentAnswer::Confirm(true) } if *id == component_id),
            "{action:?}"
        );
        app.dispatch(action);

        let (request_line, body) = server.await.expect("confirm server finished");
        assert_eq!(request_line, "POST /v1/component/event HTTP/1.1");
        assert_eq!(
            body,
            crate::shell::client::component_answer_event_body(
                session_id,
                &component_id,
                &ComponentAnswer::Confirm(true)
            )
        );

        let result = next_action(&mut app).await;
        assert!(
            matches!(
                &result,
                Action::ComponentAnswerResult { result: Ok(()), .. }
            ),
            "{result:?}"
        );
        app.dispatch(result);

        let screen = render_app_to_string(&mut app, 120, 40);
        let settled = format!("{} Confirmed", crate::shell::theme::g("✓", "+"));
        assert!(screen.contains(&settled), "{screen}");
        let next = app.chat.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('n'),
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(
            !matches!(next, Some(Action::ComponentAnswer { .. })),
            "{next:?}"
        );
    }

    #[tokio::test]
    async fn confirm_dispatch_without_session_reports_no_bound_session() {
        let mut app = offline_app();
        assert!(app.session_id.is_none());
        app.dispatch(Action::ComponentAnswer {
            component_id: "cmp-unbound".into(),
            answer: ComponentAnswer::Confirm(true),
        });
        assert!(
            app.status.contains("confirm: no bound session"),
            "{}",
            app.status
        );
        match app.actions_rx.try_recv() {
            Ok(Action::ComponentAnswerResult {
                result: Err(err), ..
            }) => {
                assert!(err.contains("no bound session"), "{err}");
            }
            other => panic!("expected Err on actions_rx, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn choice_digit_posts_selected_ids_and_settles_card() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind choice answer server");
        let address = listener.local_addr().expect("choice answer address");
        let session_id = AgentSessionId(uuid::Uuid::from_u128(0x2364));
        let component_id = "cmp-choice-answer".to_string();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept choice");
            let captured = read_json_request(&mut socket).await;
            socket
                .write_all(http_json("200 OK", r#"{"status":"delivered"}"#).as_bytes())
                .await
                .expect("write 200");
            captured
        });

        let mut app = offline_app();
        app.session_id = Some(session_id);
        app.client = DaemonClient::new(&format!("http://{address}")).expect("client");
        app.dispatch(Action::AgentEvent(Box::new(
            AgentTurnEvent::ComponentRender {
                session_id,
                component_id: component_id.clone(),
                kind: "choice".into(),
                props: serde_json::json!({
                    "question": "Which environment?",
                    "options": [
                        {"id": "prod", "label": "Production"},
                        {"id": "stage", "label": "Staging"}
                    ]
                }),
                replace: true,
            },
        )));

        let action = app
            .chat
            .handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('1'),
                crossterm::event::KeyModifiers::NONE,
            ))
            .expect("1 answers the choice");
        assert!(
            matches!(
                &action,
                Action::ComponentAnswer {
                    component_id: id,
                    answer: ComponentAnswer::Choice { selected, other: None },
                } if *id == component_id && selected == &vec!["prod".to_string()]
            ),
            "{action:?}"
        );
        app.dispatch(action);

        let (request_line, body) = server.await.expect("choice server finished");
        assert_eq!(request_line, "POST /v1/component/event HTTP/1.1");
        assert_eq!(
            body,
            crate::shell::client::component_answer_event_body(
                session_id,
                &component_id,
                &ComponentAnswer::Choice {
                    selected: vec!["prod".into()],
                    other: None,
                }
            )
        );

        let result = next_action(&mut app).await;
        assert!(
            matches!(
                &result,
                Action::ComponentAnswerResult { result: Ok(()), .. }
            ),
            "{result:?}"
        );
        app.dispatch(result);

        let screen = render_app_to_string(&mut app, 120, 40);
        assert!(screen.contains("→ Production"), "{screen}");
    }
}
