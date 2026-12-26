//! ChatComponent — the native agent surface. Re-houses the PM room's streaming
//! model (structured blocks: text, thinking, tool calls) onto the component
//! architecture, plus: permission approval cards (⌃Y allow, ⌃R allow
//! for the run, ⌃N deny, the OCEAN-185 gated flow), streaming markdown with prefix-freeze (via
//! `shell::markdown` — headings, syntax-highlighted fences, lists, blockquotes,
//! inline `code`/**bold**/*italic*), tool cards with ⌃O collapse/expand,
//! multi-line input (⌃J newline), and wheel/PageUp scrollback.

mod native_steps;
mod provider_wait;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ocean_agent_sdk::{
    live_output::LiveOutput, notices, AgentTurnEvent, AgentTurnId, AgentTurnStatus, ThinkingLevel,
    ToolCallId,
};
use ocean_core::{
    permission_answer, permission_card, DeviceChangeKind, OceanEvent, PermissionCard,
    PermissionDecision, PermissionId, RequestId, SessionGoal, SessionGoalStatus, SessionGoalUpdate,
};
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap},
    Frame,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

mod story;

pub use story::Story;

use super::{
    approval::{self, ApprovalCards, Choice, Press},
    denial::{Denial, Typed},
};
use crate::shell::{
    action::{Action, ComponentAnswer, LoginTarget, Nav, SurfaceTarget},
    app::{
        connect::ConnectAction, devices::DevicesAction, logout::LogoutAction, memory::MemoryAction,
        provider_wait::WaitAction, rewind::RewindAction,
    },
    client::SteerError,
    component::Component,
    diff::{DiffKind, DiffRow},
    errfmt,
    flow_panel::elapsed_label,
    helpers::{self, Helper},
    history::PromptHistory,
    inspect::Topic,
    kitty::{self, LogicalImage, Placement},
    markdown::Markdown,
    panel,
    running::ProviderWait,
    slash,
    theme::{self, g},
};

/// An open tool drawer shows at most this many logical body rows (newest
/// first); older rows collapse behind a "… N earlier lines" marker. Bounds
/// live-streamed output so one huge result never floods the transcript. This
/// is a per-drawer tail; ⌃O remains the global open-all override.
/// Component kinds the operator answers through `/v1/component/event`.
const ANSWERABLE_KINDS: &[&str] = &["confirm", "choice"];

const DRAWER_BODY_ROWS: usize = 40;

/// Kill-ring depth (⌃U / ⌃K push, ⌃Y yanks the newest).
const KILL_RING_CAP: usize = 10;

/// Footer hint shown while an agent turn is running and the composer is blank
/// (`Esc` only stops; `Ctrl+Enter` is inert until there is text).
const BUSY_FOOTER_HINT: &str =
    "enter steer · alt+enter queue · ctrl+enter interrupt & send · esc stop";

/// Same hint when the composer holds a draft: `Esc` then interrupts and sends
/// the draft once the turn settles instead of only stopping.
const BUSY_FOOTER_HINT_DRAFT: &str =
    "enter steer · alt+enter queue · ctrl+enter/esc interrupt & send";

/// Pick the fullest busy hint whose complete labels fit `width` cells, falling
/// back to the interrupt shortcuts alone, then to a symbol form, so narrow
/// panes never clip a shortcut mid-label.
fn busy_footer_hint(draft: bool, width: usize) -> &'static str {
    let tiers: [&'static str; 3] = if draft {
        [
            BUSY_FOOTER_HINT_DRAFT,
            "ctrl+enter/esc interrupt & send",
            "^↵/esc interrupt & send",
        ]
    } else {
        [
            BUSY_FOOTER_HINT,
            "ctrl+enter interrupt & send · esc stop",
            "^↵ interrupt & send · esc stop",
        ]
    };
    tiers
        .into_iter()
        .find(|hint| UnicodeWidthStr::width(*hint) <= width)
        .unwrap_or(tiers[2])
}

/// How a submit key (`Enter`, `Alt+Enter`, or `Tab`) routes while a turn is
/// running: plain Enter steers the active turn, while Alt+Enter and Tab append
/// to the follow-up FIFO queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BusyEnterRoute {
    Steer,
    Queue,
}

fn busy_enter_route(code: KeyCode, modifiers: KeyModifiers) -> BusyEnterRoute {
    match code {
        KeyCode::Tab => BusyEnterRoute::Queue,
        KeyCode::Enter if modifiers.contains(KeyModifiers::ALT) => BusyEnterRoute::Queue,
        _ => BusyEnterRoute::Steer,
    }
}

/// What the chat does with a steer once the daemon has answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteerOutcome {
    /// The daemon accepted the steer: show a pending line keyed by `steer_id`.
    Pending { steer_id: String },
    /// Steering is unavailable for this turn: run the text as a follow-up.
    Queue,
    /// The daemon refused the text itself: give it back to the operator.
    KeepInComposer,
}

/// Map a steer result to the chat's next step. Pure so the success and
/// fallback contract is testable without a daemon.
pub fn steer_outcome(result: &Result<String, SteerError>) -> SteerOutcome {
    match result {
        Ok(steer_id) => SteerOutcome::Pending {
            steer_id: steer_id.clone(),
        },
        Err(
            SteerError::Unsupported
            | SteerError::NoActiveTurn
            | SteerError::Full
            | SteerError::Transport,
        ) => SteerOutcome::Queue,
        Err(SteerError::Rejected | SteerError::TooLong) => SteerOutcome::KeepInComposer,
    }
}

/// One rendered unit of transcript.
enum Turn {
    /// Operator's prompt.
    User(String),
    /// A prompt accepted locally while another turn is active. It is promoted
    /// to `User` and submitted in FIFO order after the active turn finishes.
    Queued(String),
    /// Operator guidance the daemon accepted into the running turn, keyed by
    /// the daemon's `steer_id`. `pending` stays true until the turn reports
    /// the steer delivered.
    Steer {
        steer_id: String,
        text: String,
        pending: bool,
    },
    /// Ocean went on with the chat by itself, for this reason.
    Woken(String),
    /// What another chat gave this one to do.
    Task(String),
    /// Assistant visible text (accumulates deltas).
    Assistant(String),
    /// Text Ocean itself wrote into the transcript: `/help`, `/beam`, an
    /// unknown-command hint, a send-failure notice. It renders like assistant
    /// text but is not a model reply, so `/copy` skips it and streamed deltas
    /// never append to it.
    Notice(String),
    /// One line of `ocean_agent_sdk::notices`, such as a switch to another login.
    Aside(String),
    /// Extended-thinking text (accumulates deltas).
    Thinking(String),
    /// A tool call: keyed by call id, with name + lossless raw args + streamed
    /// output + status. Each call is an independent drawer — `expanded` is the
    /// per-call open state (⌃O / settings still globally open every drawer via
    /// `tools_expanded`; a body is open when either is true). When the tool is
    /// an edit tool, `diff` carries pre-computed diff-card rows and the open
    /// drawer renders those instead of raw output. Raw `args_json` is retained
    /// so the expanded body can show lossless arguments.
    Tool {
        id: ToolCallId,
        name: String,
        args_json: serde_json::Value,
        output: String,
        status: ToolStatus,
        diff: Option<Vec<DiffRow>>,
        expanded: bool,
        /// Only while the daemon says that the call is running.
        live: Option<LiveCall>,
    },
    /// An advisor aside — a note from the observer/advisor extension. Rendered as
    /// a set-off amber card, clearly not the agent's own output.
    Advisor {
        note: String,
        severity: String,
        model: String,
    },
    /// A terminal-level notice about a turn that failed or was cancelled.
    /// Rendered as a plain notice line ("✗ turn failed — …"), NOT as an advisor
    /// card — no severity label, no model attribution.
    ErrorNotice { note: String },
    /// Operator-requested cancellation is control flow, not a turn failure.
    Interrupted,
    /// Operator interrupted the running turn and sent this prompt next.
    InterruptedSent(String),
    /// A gated tool waiting on the operator (OCEAN-185). `resolved` is `None`
    /// while waiting, then whether it was allowed and how that reads.
    Permission {
        permission_id: PermissionId,
        request_id: Option<RequestId>,
        tool: String,
        /// What the call does, in one line.
        does: String,
        card: PermissionCard,
        can_always_allow: bool,
        resolved: Option<(bool, String)>,
    },
    /// A surface-neutral `component_render` artifact projected into terminal
    /// cells. The payload remains canonical JSON; this client supplies only the
    /// btop-style visual interpretation.
    Component {
        id: String,
        kind: String,
        props: serde_json::Value,
        /// For answerable components: None while waiting, including while the
        /// answer's POST is in flight; Some(answer) once the daemon accepts
        /// it. Other components leave this None.
        resolved: Option<ComponentAnswer>,
    },
}

#[derive(PartialEq)]
enum ToolStatus {
    Running,
    Ok,
    Err,
    /// The saved session has the call and no result.
    NotKept,
}

/// One visible tool-drawer header row on screen, built per frame for mouse
/// hit-testing. Coordinates are absolute terminal cells (after wrapping and
/// scroll), so a click maps to exactly the drawer whose header painted there.
#[derive(Debug)]
struct DrawerHit {
    target: DrawerTarget,
    row: u16,
    col_start: u16,
    col_end: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DrawerTarget {
    Group(ToolCallId),
    Tool(ToolCallId),
}

/// How much live output of a running call stays.
const LIVE_OUTPUT_KEPT: usize = 16 * 1024;

/// What there is to show of a running call.
#[derive(Debug, Clone, Default)]
pub struct LiveCall {
    /// Unix time, if the daemon said it.
    started_at_ms: Option<u64>,
    output: LiveOutput,
}

impl LiveCall {
    /// How long the call has been running, such as ` 42s`.
    fn elapsed(&self, now_ms: u64) -> String {
        self.started_at_ms.map_or(String::new(), |started| {
            let secs = now_ms.saturating_sub(started) / 1000;
            format!(" {}", elapsed_label(secs))
        })
    }

    /// A row with the last line that the call printed.
    fn last_line(&self, indent: &str, width: usize) -> Option<Line<'static>> {
        let line = sanitize_line(self.output.last_line()?.trim());
        let text = truncate_to_width(&format!("{indent}{line}"), width);
        Some(Line::from(Span::styled(
            text,
            Style::default().fg(theme::COMMENT),
        )))
    }
}

/// What a call shows of its run. Without a turn it has ended, even when nothing said
/// so.
fn live_call(turn: &Turn, busy: bool) -> Option<&LiveCall> {
    match turn {
        Turn::Tool { live, .. } if busy => live.as_ref(),
        _ => None,
    }
}

/// The text of the transcript that changes with the clock alone.
fn clock_text(turns: &[Turn], busy: bool, now_ms: u64) -> Vec<String> {
    let live = turns.iter().filter_map(|turn| live_call(turn, busy));
    live.map(|live| live.elapsed(now_ms)).collect()
}

fn unix_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default()
}

#[derive(Debug, Clone)]
struct ToolGroup {
    root: ToolCallId,
    start: usize,
    end: usize,
    tool_indices: Vec<usize>,
}

fn tool_groups(turns: &[Turn]) -> Vec<ToolGroup> {
    let mut groups = Vec::new();
    let mut index = 0;
    while index < turns.len() {
        if !matches!(turns[index], Turn::Tool { .. }) {
            index += 1;
            continue;
        }
        let start = index;
        let root = match &turns[index] {
            Turn::Tool { id, .. } => id.clone(),
            _ => unreachable!(),
        };
        let mut tool_indices = vec![index];
        let mut cursor = index + 1;
        let mut last_tool_end = cursor;
        while cursor < turns.len() {
            match &turns[cursor] {
                Turn::Tool { .. } => {
                    tool_indices.push(cursor);
                    last_tool_end = cursor + 1;
                    cursor += 1;
                }
                // Historical thinking is visually suppressed in collapsed mode,
                // so it must not fragment one continuous execution burst.
                Turn::Thinking(_) => cursor += 1,
                _ => break,
            }
        }
        groups.push(ToolGroup {
            root,
            start,
            end: last_tool_end,
            tool_indices,
        });
        index = last_tool_end;
    }
    groups
}

fn tool_group_counts(group: &ToolGroup, turns: &[Turn]) -> (usize, usize, usize) {
    group
        .tool_indices
        .iter()
        .fold((0, 0, 0), |(running, done, failed), index| {
            match &turns[*index] {
                Turn::Tool {
                    status: ToolStatus::Running,
                    ..
                } => (running + 1, done, failed),
                Turn::Tool {
                    status: ToolStatus::Ok,
                    ..
                } => (running, done + 1, failed),
                Turn::Tool {
                    status: ToolStatus::Err,
                    ..
                } => (running, done, failed + 1),
                _ => (running, done, failed),
            }
        })
}

/// One visible repo-local documentation link. Its cells are derived from a
/// hidden Ratatui render using the transcript's exact wrap + scroll geometry.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkHit {
    path: PathBuf,
    row: u16,
    col_start: u16,
    col_end: u16,
}

#[derive(Debug)]
struct LogicalLink {
    path: PathBuf,
    line: usize,
    span: usize,
}

/// Resolve a Markdown target to an existing documentation file inside `root`.
/// Canonicalizing both sides blocks `..` and symlink escapes. URL-like targets,
/// anchor-only links, queries, missing files, and non-doc extensions stay inert.
fn resolve_doc_link(root: &Path, target: &str) -> Option<PathBuf> {
    let target = target.trim();
    if target.is_empty()
        || target.starts_with('#')
        || target.contains("://")
        || target.contains('?')
        || target.starts_with("mailto:")
        || target.starts_with("file:")
    {
        return None;
    }
    let path = target.split_once('#').map_or(target, |(path, _)| path);
    let candidate = Path::new(path);
    let ext = candidate.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "md" | "markdown" | "mdx") {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let candidate = root.join(candidate).canonicalize().ok()?;
    candidate
        .is_file()
        .then_some(candidate)
        .filter(|path| path.starts_with(&root))
}

fn link_mask_color(index: usize) -> Color {
    let id = (index as u32).saturating_add(1);
    Color::Rgb(
        (id & 0xff) as u8,
        ((id >> 8) & 0xff) as u8,
        ((id >> 16) & 0xff) as u8,
    )
}

/// Render a style-only copy of the transcript through the same Paragraph path
/// and collapse contiguous marked cells into click rectangles. Ratatui itself
/// therefore owns word-boundary wrapping, Unicode widths, and scroll clipping.
fn project_link_hits(
    lines: &[Line<'_>],
    links: &[LogicalLink],
    body: Rect,
    scroll: u16,
) -> Vec<LinkHit> {
    if body.width == 0 || body.height == 0 || links.is_empty() {
        return Vec::new();
    }
    let mut masked = lines.to_vec();
    for line in &mut masked {
        for span in &mut line.spans {
            span.style = Style::reset();
        }
    }
    for (index, link) in links.iter().enumerate() {
        if let Some(span) = masked
            .get_mut(link.line)
            .and_then(|line| line.spans.get_mut(link.span))
        {
            span.style = Style::default().fg(link_mask_color(index));
        }
    }
    let area = Rect::new(0, 0, body.width, body.height);
    let mut buffer = Buffer::empty(area);
    Paragraph::new(masked)
        .wrap(Wrap { trim: false })
        .scroll((scroll, 0))
        .render(area, &mut buffer);

    let mut hits = Vec::new();
    for (index, link) in links.iter().enumerate() {
        let color = link_mask_color(index);
        for row in 0..body.height {
            let mut col = 0u16;
            while col < body.width {
                if buffer[(col, row)].fg != color {
                    col += 1;
                    continue;
                }
                let start = col;
                while col < body.width && buffer[(col, row)].fg == color {
                    col += 1;
                }
                hits.push(LinkHit {
                    path: link.path.clone(),
                    row: body.y + row,
                    col_start: body.x + start,
                    col_end: body.x + col,
                });
            }
        }
    }
    hits
}

/// The ⌃R fuzzy history-search overlay state (present only while open).
#[derive(Default)]
struct HistorySearch {
    /// Typed query, fuzzy-matched against history entries.
    query: String,
    /// Highlighted row in the match list.
    sel: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum DictationPhase {
    #[default]
    Idle,
    Starting,
    Recording,
    Transcribing,
}

#[derive(Default)]
struct DictationUi {
    id: Option<u64>,
    phase: DictationPhase,
    levels: VecDeque<f32>,
    started_at: Option<Instant>,
    toggle: bool,
}

impl DictationUi {
    fn accepts(&self, id: u64) -> bool {
        self.id == Some(id)
    }

    fn reset(&mut self) {
        self.id = None;
        self.phase = DictationPhase::Idle;
        self.levels.clear();
        self.started_at = None;
        self.toggle = false;
    }

    fn replaces_composer(&self) -> bool {
        matches!(
            self.phase,
            DictationPhase::Starting | DictationPhase::Recording
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum QueuePauseOwner {
    #[default]
    None,
    Terminal,
    Recovery,
    Interrupt,
}

struct PaletteCommand {
    name: String,
    desc: String,
    group: &'static str,
}

#[derive(Default)]
pub struct ChatComponent {
    /// Throughput of the LAST finished turn, exactly as the daemon reported
    /// it (provider usage when available, its estimate otherwise). Cleared on
    /// `TurnStarted` — never a stale rate dressed up as current.
    last_tok_per_s: Option<f64>,
    /// `clock_text` as last painted.
    painted_clock: Vec<String>,
    /// The helpers that the open chat has sent. The app sets them before it draws.
    pub(crate) helpers: Vec<Helper>,
    /// Authoritative provider total for the last finished turn. Unknown stays
    /// absent; cache breakdowns are not added to the total.
    last_provider_footprint: Option<u64>,
    turns: Vec<Turn>,
    input: String,
    model: Option<String>,
    busy: bool,
    /// Live "we are reconnecting" line for the status row, set by
    /// `ProviderRetrying` and cleared the moment the turn makes progress again.
    ///
    /// Deliberately status, not a transcript card: a bad link retries up to the
    /// whole budget, and one card per attempt would bury the conversation in
    /// notices about a turn that may well succeed. The status row is exactly
    /// where the misleading bare "working" was shown, so the correction belongs
    /// there.
    retry_status: Option<String>,
    /// Live "waiting for local model" line, set by `ProviderWaiting` while a
    /// local-route turn sits at the model gate or for its first token. Cleared
    /// the same way as `retry_status`: by the next delta or the turn's edges.
    waiting_status: Option<String>,
    native_steps: native_steps::NativeSteps,
    /// What this chat waits for, as last heard. See `chat/provider_wait.rs`.
    provider_wait: Option<ProviderWait>,
    /// Monotonic local identity for optimistic user echoes. Daemon admission
    /// failures may arrive after unrelated stream events, so prompt text or a
    /// tail index alone cannot safely identify the row to roll back.
    next_submission_id: u64,
    pending_submission_id: Option<u64>,
    project_command_submission: Option<u64>,
    accepted_submission_id: Option<u64>,
    accepted_turn_id: Option<AgentTurnId>,
    /// Turn id observed from the bound session's latest `TurnStarted`, so
    /// adopted turns (without a local submission) still gate `TurnFinished`
    /// settlement on the active turn id.
    observed_turn_id: Option<AgentTurnId>,
    finished_while_awaiting_ack: Vec<(AgentTurnId, AgentTurnStatus)>,
    /// Monotonic generation advanced whenever a turn settles or the session
    /// binding resets, so a late `SteerFinished` from a settled turn cannot
    /// acquire pending styling against a successor turn.
    steer_turn_generation: u64,
    /// `steer_id`s whose `SteeringDelivered` event arrived before the
    /// corresponding `SteerFinished` HTTP response, scoped to the current
    /// session binding and active turn.
    early_delivered_steer_ids: VecDeque<String>,
    /// Bounded set of `steer_id`s already added to the transcript from a
    /// `SteeringDelivered` event, so a replay (for example after a reconnect)
    /// never shows the same steer twice. Cleared only when the session
    /// binding resets.
    shown_delivered_steer_ids: VecDeque<String>,
    /// Byte-index cursor position in the composer. `None` means trailing
    /// (at `input.len()`), which is also the Default so `chat_with` and
    /// direct `input = …` writes all self-seat at the end.
    cursor: Option<usize>,
    /// Scrollback offset in lines from the bottom (0 = stick to live tail).
    scroll_back: usize,
    /// Wrapped transcript and viewport heights from the prior frame. While
    /// detached from the live tail, their combined delta keeps the same top row
    /// visible across streaming growth, composer resize, and pinned cards.
    last_wrapped_rows: Option<usize>,
    last_viewport_rows: Option<u16>,
    /// What comes before `turns`, when only the newest messages are loaded.
    older: Option<story::Older>,
    /// See [`Story`]. A running call that began before is already in `turns`.
    calls_until: Option<u64>,
    /// Prompts entered while a turn is active, submitted FIFO after a clean
    /// completion. Cancellation, turn failure, or an in-flight model switch
    /// pauses the queue so control actions cannot accidentally start more work.
    queued_prompts: VecDeque<String>,
    queued_prompts_paused: bool,
    /// Typed barrier ownership prevents Enter/probe/sync completion from
    /// releasing a pending model save or a later failed/cancelled terminal.
    queued_prompts_pause_owner: QueuePauseOwner,
    /// Independently layered model barrier. Interrupt/terminal/recovery may sit
    /// above it without destroying the exact generation the save must retire.
    queued_prompts_model_generation: Option<u64>,
    /// Monotonic identity source for new model barriers.
    queued_prompts_pause_generation: u64,
    /// Highlighted row in the `/` command palette (see `slash_matches`).
    menu_sel: usize,
    project_commands: ocean_agent_sdk::ProjectCommandCatalog,
    /// Streaming markdown renderer + frozen-block cache for assistant text.
    md: Markdown,
    /// When true, tool cards render their full output instead of a tail window.
    tools_expanded: bool,
    /// Tool-run groups opened by the operator, keyed by the first call id in
    /// each consecutive burst. Groups default closed; individual drawer state is
    /// preserved while their parent is closed.
    expanded_tool_groups: HashSet<uuid::Uuid>,
    /// Focused tool drawer (Alt-↑/↓ traverse in transcript order with wrapping;
    /// Alt-Space / Alt-Enter toggles). `None` when no drawer is focused.
    focused_drawer: Option<ToolCallId>,
    /// Per-frame map of visible drawer-header screen rows → tool id, rebuilt
    /// on every draw for mouse hit-testing. Consumed by `handle_mouse`.
    drawer_hits: Vec<DrawerHit>,
    /// The waiting approval cards the last frame showed, for ⌃Y, ⌃R and ⌃N.
    approvals: ApprovalCards,
    /// Where the turns run that this terminal started and that have asked.
    pub(crate) turn_folders: HashMap<RequestId, String>,
    /// Open while a no is written.
    denial: Option<Denial>,
    /// Exact visible cells for safe repo-local Markdown links.
    link_hits: Vec<LinkHit>,
    /// Out-of-band kitty graphics requested by the last transcript draw. App
    /// diffs and emits these only after Ratatui has painted the frame.
    image_placements: Vec<Placement>,
    /// Last rendered transcript viewport and its first wrapped logical row.
    /// App-level text selection uses these to survive scrollback movement.
    transcript_rect: Rect,
    transcript_top: usize,
    /// Drawer or documentation link armed by left-button Down. A drag clears
    /// both so text selection always wins over click activation.
    pending_drawer_click: Option<DrawerTarget>,
    pending_link_click: Option<PathBuf>,
    /// Persisted prompt history (↑/↓ recall, ⌃R search). Loaded at startup.
    history: PromptHistory,
    /// Cursor into `history` while navigating with ↑/↓; `None` when editing a
    /// fresh line rather than walking history.
    history_idx: Option<usize>,
    /// The in-progress composer text saved when ↑ first enters history, restored
    /// when ↓ walks back past the newest entry.
    draft: String,
    /// Kill ring: ⌃U / ⌃K push, ⌃Y yanks the newest (cap [`KILL_RING_CAP`]).
    kill_ring: Vec<String>,
    /// The ⌃R history-search overlay, when open.
    search: Option<HistorySearch>,
    /// Project root for `@`-file mentions; set by the app (follows the active
    /// project). `None` until first set.
    mention_root: Option<std::path::PathBuf>,
    /// Lazy, per-project file index for the `@` picker (scanned on first `@`,
    /// invalidated when `mention_root` changes).
    mention_index: Option<Vec<String>>,
    /// Highlighted row in the `@` mention picker.
    mention_sel: usize,
    pub focused: bool,
    /// Optional provider-status line shown in the welcome empty-state only.
    /// Set by the app after construction.
    pub welcome_provider_line: Option<String>,
    /// Optional pinned component rendered in a fixed footer row above the
    /// composer. Set by `component_render` with `pinned: true`; cleared by
    /// `component_unmount` targeting the pinned id. Only one slot is supported.
    pinned: Option<Turn>,
    /// Operator-controlled visibility. `/pinned hide` preserves the artifact so
    /// `/pinned show` can restore it without asking the agent to re-render.
    pinned_visible: bool,
    /// Answerable mount identity across inline turns and the pinned slot:
    /// component id -> sequence stamped by its latest answerable render. A
    /// replaced card gets a new sequence, so an answer submitted for the
    /// previous mount cannot settle it.
    answer_mounts: HashMap<String, u64>,
    /// Monotonic source for `answer_mounts` sequences.
    answer_seq: u64,
    /// Answers whose `/v1/component/event` POST is in flight:
    /// component id -> the mount sequence that submitted it.
    answer_in_flight: HashMap<String, u64>,
    /// Focused button per unresolved confirm: component id -> `true` for
    /// `[Y]`, `false` for `[N]`. Absent means the default `[Y]` focus; a new
    /// mount resets it.
    confirm_focus: HashMap<String, bool>,
    /// Cursor for an unresolved choice card: component id -> highlighted row
    /// and toggled option indexes. Absent means row 0 and nothing toggled; a
    /// new mount resets it. The trailing `other` row is `options.len()`.
    choice_cursor: HashMap<String, ChoiceCursor>,
    /// Transient microphone UI. The draft and byte cursor remain untouched
    /// behind the meter until generation-tagged text chunks arrive.
    dictation: DictationUi,
}

/// Tool-aware salient preview for a drawer header: command for bash, pattern +
/// path for grep/glob, path for file tools, url for fetch/nav, and a readable
/// scalar `key: value` fallback for unknown/MCP tools. `write`/`edit` are
/// PATH-FOCUSED here — the full payload lives in the expanded args body and the
/// approval card is a separate surface; do NOT echo file content into the
/// collapsed header. Returns a single clean line (whitespace flattened, control
/// bytes stripped); the caller truncates by terminal-cell width at render time.
fn humanize_preview(name: &str, args: &serde_json::Value) -> String {
    let s = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let joined = |parts: Vec<&str>| {
        parts
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let summary = match name {
        "bash" => s("command").to_string(),
        "glob" | "grep" => joined(vec![s("pattern"), s("path")]),
        "read" | "ls" => s("path").to_string(),
        // Mutating file tools: path only in the collapsed preview. Content and
        // old→new land in the expanded args body; the approval card is a
        // separate surface that shows the payload.
        // Path ONLY, unconditionally: even when "path" is empty/missing this
        // must NEVER fall through to the scalar fallback below, which would
        // echo `content: <file payload>` into the collapsed header.
        "write" | "edit" => return flatten_oneline(s("path")),
        "web_fetch" | "browser_navigate" => s("url").to_string(),
        _ => String::new(),
    };
    let summary = if summary.is_empty() {
        // Fallback for unknown/MCP tools and known tools whose salient arg came
        // through empty: render scalar args as `key: value` pairs.
        args.as_object()
            .map(|obj| {
                obj.iter()
                    .filter_map(|(key, value)| match value {
                        serde_json::Value::String(st) if !st.is_empty() => {
                            Some(format!("{key}: {st}"))
                        }
                        serde_json::Value::Number(n) => Some(format!("{key}: {n}")),
                        serde_json::Value::Bool(b) => Some(format!("{key}: {b}")),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" · ")
            })
            .unwrap_or_default()
    } else {
        summary
    };
    flatten_oneline(&summary)
}

/// Flatten whitespace to single spaces and drop control bytes WITHOUT
/// truncating. Used for the drawer preview before width-based truncation.
fn flatten_oneline(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

/// Truncate `s` to at most `max_width` terminal cells, appending a disclosure
/// ellipsis (`…` / `...`) when something is dropped. Unlike [`clamp_line`]
/// (char-based) this budgets by display width via `UnicodeWidthStr`, so CJK or
/// emoji arguments cannot wrap the one-row drawer header or blow the width
/// budget. The result is guaranteed to fit in `max_width` cells: if the
/// ellipsis itself is wider than `max_width`, a hard cell cut is used instead.
fn truncate_to_width(s: &str, max_width: usize) -> String {
    // Zero budget first: returning the whole string here would defeat the
    // one-row width guarantee (the early `|| max_width == 0` returned `s`
    // verbatim — a CJK/emoji argument would then wrap the header).
    if max_width == 0 {
        return String::new();
    }
    let total = UnicodeWidthStr::width(s);
    if total <= max_width {
        return s.to_string();
    }
    let ell = g("…", "...");
    let ell_w = UnicodeWidthStr::width(ell);
    let mut out = String::new();
    if max_width >= ell_w {
        let budget = max_width - ell_w;
        let mut w = 0usize;
        for c in s.chars() {
            let cw = c.width().unwrap_or(0);
            if w + cw > budget {
                break;
            }
            out.push(c);
            w += cw;
        }
        out.push_str(ell);
    } else {
        // Absurdly narrow: hard cell cut, no ellipsis room.
        let mut w = 0usize;
        for c in s.chars() {
            let cw = c.width().unwrap_or(0);
            if w + cw > max_width {
                break;
            }
            out.push(c);
            w += cw;
        }
    }
    out
}

/// Pad terminal-safe text to an exact display-cell width. Unlike format width,
/// this treats CJK and emoji as multi-cell glyphs.
fn pad_to_width(s: &str, width: usize) -> String {
    let safe = sanitize_line(s);
    let clipped = truncate_to_width(&safe, width);
    let used = UnicodeWidthStr::width(clipped.as_str());
    format!("{clipped}{}", " ".repeat(width.saturating_sub(used)))
}

/// Make a line of tool/diff output terminal-safe. ratatui does NOT expand
/// tabs: a raw `\t` makes the terminal jump to its own tab stop, every cell
/// after it paints misaligned, and ratatui's diffing (which believes its own
/// cell math) leaves smeared "bleed" that never clears. Other control chars
/// (ESC sequences, `\r`) can recolor or move the cursor under ratatui's feet
/// the same way. Tabs become 4 spaces; other control chars drop.
pub(crate) fn sanitize_line(s: &str) -> String {
    if !s.chars().any(|c| c.is_control()) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// A message somebody typed: its first line after `mark`, the others beneath.
fn typed_lines(mark: Span<'static>, text: &str, style: Style) -> Vec<Line<'static>> {
    let mut mark = Some(mark);
    let lines = text.split('\n').map(|line| {
        let start = mark.take().unwrap_or_else(|| Span::raw("  "));
        Line::from(vec![start, Span::styled(sanitize_line(line), style)])
    });
    lines.collect()
}

/// Row cursor for a pending `choice` card. `row` is the highlighted option
/// (the trailing `other` row is `options.len()`). `toggled` holds indexes of
/// checked options when `multi` is set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ChoiceCursor {
    row: usize,
    toggled: std::collections::BTreeSet<usize>,
}

/// Which control is focused on the newest unresolved answerable card.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CardFocus {
    Confirm(bool),
    Choice(ChoiceCursor),
}

/// `(id, label, description)` for each `choice` option with a non-empty id
/// and label. Entries missing either are skipped. Description is empty when
/// the field is absent.
fn choice_options(props: &serde_json::Value) -> Vec<(String, String, String)> {
    let Some(options) = props.get("options").and_then(|value| value.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for option in options {
        let id = option
            .get("id")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let label = option
            .get("label")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if id.is_empty() || label.is_empty() {
            continue;
        }
        let description = option
            .get("description")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string();
        out.push((id.to_string(), label.to_string(), description));
    }
    out
}

/// Boolean `choice` prop. Missing or non-boolean values are false.
fn choice_flag(props: &serde_json::Value, flag: &str) -> bool {
    props
        .get(flag)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// `"→ "` plus selected labels (or the id) and `other`, joined by `", "`.
fn choice_summary(props: &serde_json::Value, selected: &[String], other: Option<&str>) -> String {
    let options = choice_options(props);
    let mut parts: Vec<String> = selected
        .iter()
        .map(|id| {
            options
                .iter()
                .find(|(option_id, _, _)| option_id == id)
                .map(|(_, label, _)| label.clone())
                .unwrap_or_else(|| id.clone())
        })
        .collect();
    if let Some(other) = other {
        parts.push(other.to_string());
    }
    format!("→ {}", parts.join(", "))
}

fn choice_toggled_ids(
    options: &[(String, String, String)],
    toggled: &std::collections::BTreeSet<usize>,
) -> Vec<String> {
    toggled
        .iter()
        .filter_map(|index| options.get(*index).map(|(id, _, _)| id.clone()))
        .collect()
}

/// Project the portable `component_render` contract into a compact terminal
/// artifact. This is intentionally a pure local projection: the JSON is not
/// added to model context and no terminal layout data crosses the daemon.
///
/// `focus` is the cursor of this card when it is the newest unresolved
/// answerable component. `CardFocus::Confirm` reverses that button (`true`
/// for `[Y]`). `CardFocus::Choice` reverses `cursor.row` and supplies
/// multi-select marks. `None` renders the card with no cursor highlight.
fn component_lines(
    kind: &str,
    props: &serde_json::Value,
    width: usize,
    focus: Option<&CardFocus>,
) -> Vec<Line<'static>> {
    let title = props
        .get("title")
        .or_else(|| props.get("label"))
        .or_else(|| props.get("question"))
        .and_then(|v| v.as_str())
        .unwrap_or(kind);
    let inner = width.saturating_sub(6).clamp(8, 48);
    let title = truncate_to_width(&sanitize_line(title), inner.saturating_sub(2));
    let title_width = UnicodeWidthStr::width(title.as_str());
    let rule = "─".repeat(inner.saturating_sub(title_width + 1));
    let header = format!("  ╭─{title} {rule}");
    let mut lines = vec![Line::from(Span::styled(
        header,
        Style::default().fg(theme::EDGE),
    ))];
    let row = |text: String, color| {
        let safe = sanitize_line(&text);
        let clipped = truncate_to_width(&safe, inner);
        Line::from(vec![
            Span::styled("  │ ", Style::default().fg(theme::EDGE)),
            Span::styled(clipped, Style::default().fg(color)),
        ])
    };
    match kind {
        "progress" => {
            let value = props.get("value").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let max = props
                .get("max")
                .and_then(|v| v.as_f64())
                .unwrap_or(1.0)
                .max(f64::EPSILON);
            let ratio = (value / max).clamp(0.0, 1.0);
            let bar_w = inner.saturating_sub(9).max(4);
            let filled = (ratio * bar_w as f64).round() as usize;
            lines.push(row(
                format!(
                    "{} {} {:>3}%",
                    "█".repeat(filled),
                    "░".repeat(bar_w - filled),
                    (ratio * 100.0).round()
                ),
                theme::CYAN,
            ));
        }
        "stat" => {
            for stat in props
                .get("stats")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .take(4)
            {
                let label = stat
                    .get("label")
                    .and_then(|v| v.as_str())
                    .unwrap_or("metric");
                let value = stat
                    .get("value")
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "—".into())
                    .trim_matches('"')
                    .to_string();
                let delta = stat.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                lines.push(row(format!("{label:<14} {value:>10}  {delta}"), theme::FG));
            }
        }
        "chart" => {
            let series = props
                .get("series")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let values: Vec<f64> = series
                .iter()
                .filter_map(|point| point.get("value").and_then(|v| v.as_f64()))
                .collect();
            if values.is_empty() {
                lines.push(row("(no data)".into(), theme::COMMENT));
            } else {
                let max = values
                    .iter()
                    .copied()
                    .fold(0.0_f64, f64::max)
                    .max(f64::EPSILON);
                let glyphs = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
                let start = values.len().saturating_sub(inner);
                let graph: String = values[start..]
                    .iter()
                    .map(|v| glyphs[((v / max * 7.0).round() as usize).min(7)])
                    .collect();
                let last = values.last().copied().unwrap_or_default();
                lines.push(row(format!("{graph}  {last:.2}"), theme::CYAN));
            }
        }
        "timeline" => {
            for step in props
                .get("steps")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .take(6)
            {
                let label = step.get("label").and_then(|v| v.as_str()).unwrap_or("step");
                let status = step
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("pending");
                let (mark, color) = match status {
                    "done" => ("●", theme::GREEN),
                    "active" => ("◉", theme::CYAN),
                    "error" => ("✗", theme::RED),
                    _ => ("○", theme::COMMENT),
                };
                lines.push(row(format!("{mark} {label}  {status}"), color));
            }
        }
        "callout" => {
            let body = props.get("body").and_then(|v| v.as_str()).unwrap_or("");
            let color = match props.get("variant").and_then(|v| v.as_str()) {
                Some("success") => theme::GREEN,
                Some("warn") => theme::YELLOW,
                Some("error") => theme::RED,
                _ => theme::CYAN,
            };
            for text in body.lines().take(3) {
                lines.push(row(truncate_to_width(&sanitize_line(text), inner), color));
            }
        }
        "confirm" => {
            let body = props.get("body").and_then(|v| v.as_str()).unwrap_or("");
            let variant = props.get("variant").and_then(|v| v.as_str());
            let color = match variant {
                Some("error") => theme::RED,
                _ => theme::YELLOW,
            };
            for text in body.lines().take(2) {
                lines.push(row(truncate_to_width(&sanitize_line(text), inner), color));
            }
            let (yes, no) = match props.get("confirm_label").and_then(|v| v.as_str()) {
                Some(confirm_label) => {
                    let cancel_label = props
                        .get("cancel_label")
                        .and_then(|v| v.as_str())
                        .unwrap_or("n");
                    (
                        format!("[Y] {confirm_label}"),
                        format!("[N] {cancel_label}"),
                    )
                }
                None => ("[Y] confirm".to_string(), "[N] cancel".to_string()),
            };
            let confirm_focus = match focus {
                Some(CardFocus::Confirm(yes)) => Some(*yes),
                _ => None,
            };
            lines.push(confirm_buttons_line(&yes, &no, confirm_focus, inner));
        }
        "choice" => {
            let options = choice_options(props);
            let multi = choice_flag(props, "multi");
            let cursor = match focus {
                Some(CardFocus::Choice(cursor)) => Some(cursor),
                _ => None,
            };
            let mut rows: Vec<(String, bool)> = Vec::with_capacity(options.len() + 1);
            for (index, (_id, label, description)) in options.iter().enumerate() {
                let key = if index < 9 {
                    (index + 1).to_string()
                } else {
                    " ".to_string()
                };
                let mut text = format!("{key} ");
                if multi {
                    let checked = cursor.is_some_and(|cursor| cursor.toggled.contains(&index));
                    text.push_str(if checked { "[x] " } else { "[ ] " });
                }
                text.push_str(label);
                if !description.is_empty() {
                    text.push_str(" — ");
                    text.push_str(description);
                }
                rows.push((text, cursor.is_some_and(|cursor| cursor.row == index)));
            }
            if choice_flag(props, "allow_other") {
                let other = options.len();
                rows.push((
                    "o other".to_string(),
                    cursor.is_some_and(|cursor| cursor.row == other),
                ));
            }
            for (text, highlighted) in rows {
                let clipped = truncate_to_width(&sanitize_line(&text), inner);
                let mut gutter = Style::default().fg(theme::EDGE);
                let mut text_style = Style::default().fg(theme::FG);
                if highlighted {
                    gutter = gutter.add_modifier(Modifier::REVERSED);
                    text_style = text_style.add_modifier(Modifier::REVERSED);
                }
                lines.push(Line::from(vec![
                    Span::styled("  │ ", gutter),
                    Span::styled(clipped, text_style),
                ]));
            }
        }
        "table" => {
            let columns = props
                .get("columns")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>())
                .unwrap_or_default();
            let rows = props
                .get("rows")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_array()).collect::<Vec<_>>())
                .unwrap_or_default();
            if columns.is_empty() || rows.is_empty() {
                lines.push(row("(empty table)".into(), theme::COMMENT));
            } else {
                let col_w = (inner.saturating_sub(columns.len() * 2)) / columns.len().max(1);
                let fit = |s: &str| pad_to_width(s, col_w);
                // Header row
                let hdr: String = columns
                    .iter()
                    .map(|c| fit(c))
                    .collect::<Vec<_>>()
                    .join("  ");
                lines.push(Line::from(vec![
                    Span::styled("  │ ", Style::default().fg(theme::EDGE)),
                    Span::styled(
                        hdr,
                        Style::default()
                            .fg(theme::CYAN)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]));
                // Separator
                let sep: String = columns
                    .iter()
                    .map(|_| "─".repeat(col_w))
                    .collect::<Vec<_>>()
                    .join("  ");
                lines.push(Line::from(vec![
                    Span::styled("  │ ", Style::default().fg(theme::EDGE)),
                    Span::styled(sep, Style::default().fg(theme::EDGE)),
                ]));
                // Data rows
                for row_data in rows.iter().take(8) {
                    let r: String = columns
                        .iter()
                        .enumerate()
                        .map(|(i, _)| {
                            let cell = row_data.get(i).and_then(|v| v.as_str()).unwrap_or("");
                            fit(cell)
                        })
                        .collect::<Vec<_>>()
                        .join("  ");
                    lines.push(Line::from(vec![
                        Span::styled("  │ ", Style::default().fg(theme::EDGE)),
                        Span::styled(r, Style::default().fg(theme::FG)),
                    ]));
                }
            }
        }
        "code" => {
            let code = props
                .get("code")
                .or_else(|| props.get("content"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let lang = props.get("language").and_then(|v| v.as_str()).unwrap_or("");
            if !lang.is_empty() {
                lines.push(row(format!("language: {lang}"), theme::COMMENT));
            }
            for text in code.lines().take(12) {
                lines.push(row(
                    truncate_to_width(&sanitize_line(text), inner),
                    theme::FG,
                ));
            }
            if code.lines().count() > 12 {
                lines.push(row(
                    format!("… {} more lines", code.lines().count() - 12),
                    theme::COMMENT,
                ));
            }
        }
        "diff" => {
            let unified = props
                .get("unified")
                .or_else(|| props.get("content"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let filename = props.get("filename").and_then(|v| v.as_str());
            if let Some(f) = filename {
                lines.push(row(format!("file: {f}"), theme::COMMENT));
            }
            for text in unified.lines().take(16) {
                let (color, prefix) = if text.starts_with('+') {
                    (theme::GREEN, text)
                } else if text.starts_with('-') {
                    (theme::RED, text)
                } else if text.starts_with("@@") {
                    (theme::CYAN, text)
                } else {
                    (theme::COMMENT, text)
                };
                lines.push(row(truncate_to_width(&sanitize_line(prefix), inner), color));
            }
        }
        "file_tree" => {
            let entries = props
                .get("entries")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            fn walk_tree(
                entries: &[serde_json::Value],
                prefix: &str,
                out: &mut Vec<(String, Color)>,
            ) {
                for (i, entry) in entries.iter().enumerate() {
                    let name = entry.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                    let is_dir = entry.get("type").and_then(|v| v.as_str()) == Some("dir");
                    let last = i + 1 == entries.len();
                    let (conn, child_prefix) = if last {
                        ("└── ", "    ")
                    } else {
                        ("├── ", "│   ")
                    };
                    let display =
                        format!("{prefix}{conn}{}{}", name, if is_dir { "/" } else { "" });
                    out.push((display, if is_dir { theme::CYAN } else { theme::FG }));
                    if is_dir {
                        if let Some(children) = entry.get("children").and_then(|v| v.as_array()) {
                            walk_tree(children, &format!("{prefix}{child_prefix}"), out);
                        }
                    }
                }
            }
            let mut tree_lines: Vec<(String, Color)> = Vec::new();
            walk_tree(&entries, "", &mut tree_lines);
            for (text, color) in tree_lines.iter().take(14) {
                lines.push(row(truncate_to_width(&sanitize_line(text), inner), *color));
            }
            if tree_lines.len() > 14 {
                lines.push(row(
                    format!("… {} more entries", tree_lines.len() - 14),
                    theme::COMMENT,
                ));
            }
        }
        "gallery" => {
            let images = props
                .get("images")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if images.is_empty() {
                lines.push(row("(no images)".into(), theme::COMMENT));
            } else {
                for img in images.iter().take(4) {
                    let caption = img
                        .get("caption")
                        .and_then(|v| v.as_str())
                        .unwrap_or("image");
                    let src = img.get("src").and_then(|v| v.as_str()).unwrap_or("");
                    let local = src.strip_prefix("file://").unwrap_or(src);
                    lines.push(row(format!("🖼 {caption}  {local}"), theme::CYAN));
                }
                if images.len() > 4 {
                    lines.push(row(
                        format!("… {} more images", images.len() - 4),
                        theme::COMMENT,
                    ));
                }
            }
        }
        _ => lines.push(row(
            format!("{kind} component (web-only projection)"),
            theme::COMMENT,
        )),
    }
    lines.push(Line::from(Span::styled(
        format!("  ╰{}", "─".repeat(inner + 3)),
        Style::default().fg(theme::EDGE),
    )));
    lines
}

/// One confirm button row: `[Y] …  [N] …`, clipped to `inner` cells, with the
/// focused button reversed.
fn confirm_buttons_line(yes: &str, no: &str, focus: Option<bool>, inner: usize) -> Line<'static> {
    let style = |focused: bool| {
        let base = Style::default().fg(theme::FG);
        if focused {
            base.add_modifier(Modifier::REVERSED)
        } else {
            base
        }
    };
    let yes = truncate_to_width(&sanitize_line(yes), inner);
    let left = inner.saturating_sub(UnicodeWidthStr::width(yes.as_str()));
    let mut spans = vec![
        Span::styled("  │ ", Style::default().fg(theme::EDGE)),
        Span::styled(yes, style(focus == Some(true))),
    ];
    if left > 2 {
        spans.push(Span::styled("  ", Style::default().fg(theme::FG)));
        spans.push(Span::styled(
            truncate_to_width(&sanitize_line(no), left - 2),
            style(focus == Some(false)),
        ));
    }
    Line::from(spans)
}

/// Transcript projection for components that can own image pixels. Pinned
/// components intentionally keep the compact `component_lines` projection;
/// only scrollable transcript galleries reserve graphics rows.
fn component_projection(
    kind: &str,
    props: &serde_json::Value,
    width: usize,
    image_base: &Path,
    focus: Option<&CardFocus>,
) -> (Vec<Line<'static>>, Vec<LogicalImage>) {
    let base = component_lines(kind, props, width, focus);
    if kind != "gallery" {
        return (base, Vec::new());
    }
    let images = props
        .get("images")
        .and_then(|value| value.as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    if images.is_empty() {
        return (base, Vec::new());
    }

    // `component_lines` emits header, one row per first four images, optional
    // overflow row, footer. Rebuild that narrow section while preserving its
    // established terminal styling and reserve rows only for resolvable images.
    let shown = images.len().min(4);
    let mut lines = Vec::with_capacity(base.len() + shown * 8);
    let mut logical = Vec::new();
    if let Some(header) = base.first() {
        lines.push(header.clone());
    }
    for (index, image) in images.iter().take(shown).enumerate() {
        if let Some(card) = base.get(index + 1) {
            lines.push(card.clone());
        }
        let source = image
            .get("src")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let Some(path) = kitty::resolve_local_png(image_base, image_base, source) else {
            continue;
        };
        let line = lines.len();
        for _ in 0..crate::shell::markdown::INLINE_IMAGE_ROWS {
            lines.push(Line::from(""));
        }
        logical.push(LogicalImage {
            path,
            line,
            rows: crate::shell::markdown::INLINE_IMAGE_ROWS,
        });
    }
    lines.extend(base.into_iter().skip(shown + 1));
    (lines, logical)
}

/// Render one diff-card row: a coloured gutter sigil + the (possibly word-diffed)
/// body on the dark bed. Changed word runs carry `Modifier::REVERSED` (SGR
/// inverse), matching OMP's intra-line diff highlight.
pub(crate) fn diff_line(row: &DiffRow, body_width: usize) -> Line<'static> {
    let (gutter, gutter_fg, body_fg, dim) = match row.kind {
        DiffKind::Del => (g("-", "-"), theme::RED, theme::RED, false),
        DiffKind::Add => (g("+", "+"), theme::GREEN, theme::GREEN, false),
        DiffKind::Context => (" ", theme::EDGE, theme::COMMENT, false),
        DiffKind::Header => (g("┆", ":"), theme::COMMENT, theme::COMMENT, true),
    };
    let prefix = format!("    {gutter} ");
    let prefix_w = UnicodeWidthStr::width(prefix.as_str());
    let budget = body_width.saturating_sub(prefix_w);
    let mut spans: Vec<Span> = vec![Span::styled(prefix, Style::default().fg(gutter_fg))];
    let seg_style = |changed: bool| {
        let mut style = Style::default().fg(body_fg).bg(theme::BG_DARK);
        if dim {
            style = style.add_modifier(Modifier::DIM);
        }
        if changed {
            style = style.add_modifier(Modifier::REVERSED);
        }
        style
    };
    // Fast path: the whole row fits within the budget — keep per-segment
    // styling verbatim (no ellipsis).
    let total_body: usize = row
        .segs
        .iter()
        .map(|seg| UnicodeWidthStr::width(sanitize_line(&seg.text).as_str()))
        .sum();
    if total_body <= budget {
        for seg in &row.segs {
            spans.push(Span::styled(
                sanitize_line(&seg.text),
                seg_style(seg.changed),
            ));
        }
        return Line::from(spans);
    }
    // Truncation path: walk segments cell-by-cell; reserve an ellipsis (or hard
    // cut when even the ellipsis won't fit) and stop once the budget is
    // exhausted. Colouring is preserved on the kept prefix.
    let ell = g("…", "...");
    let ell_w = UnicodeWidthStr::width(ell);
    let (limit, use_ellipsis) = if budget >= ell_w {
        (budget - ell_w, true)
    } else {
        (budget, false)
    };
    let mut used = 0usize;
    'outer: for seg in &row.segs {
        let style = seg_style(seg.changed);
        let clean = sanitize_line(&seg.text);
        let mut buf = String::new();
        for c in clean.chars() {
            let cw = c.width().unwrap_or(0);
            if used + cw > limit {
                if !buf.is_empty() {
                    spans.push(Span::styled(buf, style));
                }
                if use_ellipsis {
                    spans.push(Span::styled(
                        ell.to_string(),
                        Style::default().fg(body_fg).bg(theme::BG_DARK),
                    ));
                }
                break 'outer;
            }
            buf.push(c);
            used += cw;
        }
        if !buf.is_empty() {
            spans.push(Span::styled(buf, style));
        }
    }
    Line::from(spans)
}

/// Flatten whitespace to single spaces and truncate to `max` chars with an
/// ellipsis.
fn one_line(s: &str, max: usize) -> String {
    // Flatten whitespace, then drop any remaining control bytes: this string
    // lands in a ratatui `Span`, and one raw ESC/CSI sequence repaints the
    // terminal underneath ratatui's cell math (the collapsed-card screen
    // smear). `split_whitespace` already eats tabs/newlines/CRs; ESC is NOT
    // whitespace and would sail through without the filter.
    let flat: String = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if flat.chars().count() > max {
        let head: String = flat.chars().take(max.saturating_sub(1)).collect();
        format!("{head}{}", g("…", "..."))
    } else {
        flat
    }
}

/// Truncate a single line to `max` chars with an ellipsis, preserving internal
/// whitespace (unlike [`one_line`], which flattens it — wrong for tool-output
/// previews where indentation is signal). Used by collapsed tool cards so each
/// tail line costs exactly one screen row: without this, a tool returning one
/// giant single-line blob (JSON from recall/lsp/MCP results) wraps into
/// hundreds of rows and defeats the tail window entirely.
fn clamp_line(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        let head: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{head}{}", g("…", "..."))
    } else {
        s.to_string()
    }
}

/// Normalize a bracketed paste for the composer: CRLF/CR become plain
/// newlines (kept — the composer is multi-line via ⌃J), tabs become four
/// spaces, and every other control byte drops (an ESC sequence must never
/// reach a `Span`). Pasted newlines are CONTENT, never synthetic Enter
/// presses — the pre-bracketed-paste terminal replayed them as real key
/// events and auto-submitted mid-paste.
pub(crate) fn paste_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn dictation_level_glyph(level: f32) -> &'static str {
    match (level.clamp(0.0, 1.0) * 7.0).round() as u8 {
        0 => g("▁", "."),
        1 => g("▂", ":"),
        2 => g("▃", "-"),
        3 => g("▄", "="),
        4 => g("▅", "+"),
        5 => g("▆", "*"),
        6 => g("▇", "#"),
        _ => g("█", "@"),
    }
}

fn dictation_needs_separator(before: Option<char>, next: Option<char>) -> bool {
    before.is_some_and(|ch| !ch.is_whitespace() && !"([{/'\"".contains(ch))
        && next.is_some_and(|ch| !ch.is_whitespace() && !",.;:!?)]}".contains(ch))
}

fn dictation_level_color(level: f32) -> Color {
    let level = level.clamp(0.0, 1.0);
    let (start, end, t) = if level <= 0.7 {
        ((0x00, 0x5f, 0xaf), (0x00, 0xd7, 0xd7), level / 0.7)
    } else if level <= 0.88 {
        ((0x00, 0xd7, 0xd7), (0xff, 0xb2, 0x24), (level - 0.7) / 0.18)
    } else {
        (
            (0xff, 0xb2, 0x24),
            (0xff, 0x4d, 0x67),
            (level - 0.88) / 0.12,
        )
    };
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    Color::Rgb(
        mix(start.0, end.0),
        mix(start.1, end.1),
        mix(start.2, end.2),
    )
}

impl ChatComponent {
    /// Construct the chat surface with prompt history loaded from disk (for
    /// ↑/↓ recall and ⌃R search). `Default` leaves history empty — used in
    /// tests that don't touch disk.
    pub fn new() -> Self {
        Self {
            history: PromptHistory::load(),
            pinned_visible: true,
            ..Default::default()
        }
    }

    /// Visible inline images from the most recent draw. Pixels are emitted by
    /// App after Ratatui completes the frame so its cell diff stays authoritative.
    pub fn image_placements(&self) -> &[Placement] {
        &self.image_placements
    }

    /// Plain-Space hold may arm only when composer overlays are absent and no
    /// earlier dictation generation still owns the prompt box.
    pub fn can_start_dictation(&self) -> bool {
        self.dictation.phase == DictationPhase::Idle && !self.overlay_active()
    }

    /// Capture owns ordinary input while the live meter replaces the composer
    /// until recording stops or Esc cancels.
    pub fn dictation_blocks_input(&self) -> bool {
        self.dictation.replaces_composer()
    }

    /// Keep redraws moving at meter cadence while live capture replaces the
    /// composer.
    pub fn dictation_is_active(&self) -> bool {
        self.dictation.replaces_composer()
    }

    /// Whether a stopped capture is waiting on `/v1/voice/stt` while the
    /// composer stays usable.
    pub fn dictation_transcribing(&self) -> bool {
        self.dictation.phase == DictationPhase::Transcribing
    }

    /// Whether the active capture was started as a toggle (`Option+Space`)
    /// rather than hold-to-talk. False when no dictation generation is live.
    pub fn dictation_is_toggle(&self) -> bool {
        self.dictation.toggle
    }

    /// Elapsed duration and latest normalized input level (`0.0..=1.0`) while
    /// actively recording voice dictation. Returns `None` outside `Recording`.
    pub fn dictation_recording_state(&self) -> Option<(Duration, f32)> {
        if self.dictation.phase != DictationPhase::Recording {
            return None;
        }
        let elapsed = self
            .dictation
            .started_at
            .map_or(Duration::ZERO, |started| started.elapsed());
        let level = self
            .dictation
            .levels
            .back()
            .copied()
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        Some((elapsed, level))
    }

    #[cfg(test)]
    pub fn composer_text(&self) -> &str {
        &self.input
    }

    fn draw_dictation(&self, frame: &mut Frame, area: Rect) {
        self.draw_dictation_with_max_secs(frame, area, crate::shell::dictation::max_capture_secs());
    }

    fn draw_dictation_with_max_secs(&self, frame: &mut Frame, area: Rect, max_secs: u64) {
        frame.render_widget(
            Block::default().style(Style::default().bg(theme::BG_DARK)),
            area,
        );
        if area.width == 0 || area.height == 0 {
            return;
        }
        for row in 0..area.height {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    g("▎", "|"),
                    Style::default().fg(theme::CYAN).bg(theme::BG_DARK),
                )),
                Rect::new(area.x, area.y + row, 1, 1),
            );
        }

        let elapsed_dur = self
            .dictation
            .started_at
            .map_or(Duration::ZERO, |started| started.elapsed());
        let elapsed = elapsed_dur.as_secs_f32();
        let (mark, label, hint, color) = match self.dictation.phase {
            DictationPhase::Starting => (
                g("◌", "o"),
                "OPENING MICROPHONE".to_string(),
                "Esc cancels".to_string(),
                theme::BLUE,
            ),
            DictationPhase::Recording => {
                let remaining_secs = max_secs.saturating_sub(elapsed_dur.as_secs());
                let near_cap =
                    max_secs > 0 && remaining_secs <= crate::shell::status::RECORDING_CAP_WARN_SECS;
                let base_label = format!(
                    "VOICE  {:02}:{:04.1}",
                    (elapsed / 60.0) as u32,
                    elapsed % 60.0
                );
                let label = if near_cap {
                    let sep = g("·", "-");
                    format!("{base_label}  {sep} {remaining_secs}s left")
                } else {
                    base_label
                };
                let hint = if self.dictation.toggle {
                    "Option+Space to transcribe".to_string()
                } else {
                    "release SPACE to transcribe".to_string()
                };
                let color = if near_cap { theme::YELLOW } else { theme::CYAN };
                (g("●", "*"), label, hint, color)
            }
            DictationPhase::Idle | DictationPhase::Transcribing => return,
        };
        let content_w = area.width.saturating_sub(3) as usize;
        let header = clamp_line(&format!("  {mark} {label}"), content_w);
        frame.render_widget(
            Paragraph::new(Span::styled(
                header,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ))
            .style(Style::default().bg(theme::BG_DARK)),
            Rect::new(area.x + 1, area.y, area.width.saturating_sub(1), 1),
        );

        if area.height > 1 {
            let wave_w = area.width.saturating_sub(4) as usize;
            let history_len = self.dictation.levels.len();
            let start = history_len.saturating_sub(wave_w);
            let left_pad = wave_w.saturating_sub(history_len);
            let mut wave = vec![Span::raw("  ")];
            for column in 0..wave_w {
                let level = if column < left_pad {
                    0.0
                } else {
                    self.dictation
                        .levels
                        .get(start + column - left_pad)
                        .copied()
                        .unwrap_or(0.0)
                };
                let style = Style::default()
                    .fg(dictation_level_color(level))
                    .bg(theme::BG_DARK);
                wave.push(Span::styled(dictation_level_glyph(level), style));
            }
            frame.render_widget(
                Paragraph::new(Line::from(wave)).style(Style::default().bg(theme::BG_DARK)),
                Rect::new(area.x + 1, area.y + 1, area.width.saturating_sub(1), 1),
            );
        }

        if area.height > 2 {
            let level = self.dictation.levels.back().copied().unwrap_or(0.0);
            let meter_w = area.width.saturating_sub(16) as usize;
            let filled = (level * meter_w as f32).round() as usize;
            let mut meter = vec![Span::styled(
                "  INPUT ",
                Style::default().fg(theme::COMMENT),
            )];
            for column in 0..meter_w {
                let (glyph, color) = if column < filled {
                    (
                        g("▓", "#"),
                        dictation_level_color(column as f32 / meter_w.max(1) as f32),
                    )
                } else {
                    (g("░", "."), theme::EDGE)
                };
                meter.push(Span::styled(glyph, Style::default().fg(color)));
            }
            meter.push(Span::styled(
                format!(" {:>3}%", (level * 100.0).round() as u8),
                Style::default().fg(color),
            ));
            frame.render_widget(
                Paragraph::new(Line::from(meter)).style(Style::default().bg(theme::BG_DARK)),
                Rect::new(area.x + 1, area.y + 2, area.width.saturating_sub(1), 1),
            );
        }

        if area.height > 3 {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    clamp_line(&format!("  {hint}"), content_w),
                    Style::default().fg(theme::COMMENT),
                ))
                .style(Style::default().bg(theme::BG_DARK)),
                Rect::new(area.x + 1, area.y + 3, area.width.saturating_sub(1), 1),
            );
        }
    }

    /// Inject visual-harness components when `OCEAN_TUI_COMPONENT_DEMO` is set.
    /// Call this AFTER session resume so `load_history` doesn't wipe them.
    /// Each component is contextualized to the ocean-os project — real file
    /// names, real PR history, real build metrics.
    pub fn maybe_inject_demo(&mut self) {
        if std::env::var_os("OCEAN_TUI_COMPONENT_DEMO").is_none() {
            return;
        }
        self.turns.extend([
            // ── callout: what this is ──────────────────────────────────────
            Turn::Component {
                id: "demo-intro".into(),
                kind: "callout".into(),
                props: serde_json::json!({
                    "title": "Component projection demo",
                    "variant": "info",
                    "body": "ocean-os · main · 31 MB daemon · 274+10 TUI tests\n\
                             11 of 17 render-protocol kinds projected into the terminal.\n\
                             All data below is live project state — real files, real PRs."
                }),
                resolved: None,
            },
            // ── stat: build metrics ───────────────────────────────────────
            Turn::Component {
                id: "demo-stats".into(),
                kind: "stat".into(),
                props: serde_json::json!({
                    "title": "ocean-os build · main",
                    "stats": [
                        {"label": "daemon",    "value": "31 MB",   "delta": "release"},
                        {"label": "ocean-tui",  "value": "11 MB",   "delta": "release"},
                        {"label": "tests",      "value": "284",     "delta": "▲ 10"},
                        {"label": "open PRs",   "value": "0",       "delta": "clean"}
                    ]
                }),
                resolved: None,
            },
            // ── timeline: recent PR merges ────────────────────────────────
            Turn::Component {
                id: "demo-pr-timeline".into(),
                kind: "timeline".into(),
                props: serde_json::json!({
                    "title": "Recent PR merges → main",
                    "steps": [
                        {"label": "#277 shell halt CI window",       "status": "done"},
                        {"label": "#276 TUI launch chooser",         "status": "done"},
                        {"label": "#275 build compat enforcement",   "status": "done"},
                        {"label": "readline composer follow-ups",    "status": "done"},
                        {"label": "TUI shell rebuild + lifeline",    "status": "done"},
                        {"label": "component-projection spike",     "status": "active"}
                    ]
                }),
                resolved: None,
            },
            // ── table: TUI crate file map ────────────────────────────────
            Turn::Component {
                id: "demo-table".into(),
                kind: "table".into(),
                props: serde_json::json!({
                    "title": "crates/ocean-tui/src/shell/ layout",
                    "columns": ["file", "lines", "role"],
                    "rows": [
                        ["app.rs",        "3895",  "Elm loop + dispatch"],
                        ["chat.rs",       "5271",  "transcript + composer + components"],
                        ["session_rail.rs","~340", "session browser sidebar"],
                        ["file_tree.rs",  "~220", "project file browser"],
                        ["editor.rs",     "~190", "text editor pane"],
                        ["graph.rs",      "~700", "agent graph viewer"],
                        ["slash.rs",      "~110", "/command dispatch"]
                    ]
                }),
                resolved: None,
            },
            // ── code: component renderer entry point ─────────────────────
            Turn::Component {
                id: "demo-code".into(),
                kind: "code".into(),
                props: serde_json::json!({
                    "title": "ComponentRender handler in chat.rs",
                    "language": "rust",
                    "code": "AgentTurnEvent::ComponentRender {\n    component_id, kind, props, replace, ..\n} => {\n    let pinned = props.get(\"pinned\")\n        .and_then(|v| v.as_bool()).unwrap_or(false);\n    if pinned { self.pinned = Some(/* ... */); }\n    if *replace { self.turns.retain(/* ... */); }\n    self.turns.push(Turn::Component { id, kind, props });\n}"
                }),
                resolved: None,
            },
            // ── diff: hook change we just made ───────────────────────────
            Turn::Component {
                id: "demo-diff".into(),
                kind: "diff".into(),
                props: serde_json::json!({
                    "title": "Fix: demo inject after session resume (app.rs)",
                    "unified": "@@ -483,6 +483,9 @@\n             app.bind_session_with(id, false);\n             app.rail.live_id = Some(id.0.to_string());\n         }\n+        // Inject visual-harness components AFTER session resume\n+        // so load_history doesn't overwrite them.\n+        app.chat.maybe_inject_demo();\n         app"
                }),
                resolved: None,
            },
            // ── file_tree: TUI crate structure ───────────────────────────
            Turn::Component {
                id: "demo-ftree".into(),
                kind: "file_tree".into(),
                props: serde_json::json!({
                    "title": "crates/ocean-tui/",
                    "entries": [
                        {"name": "src/", "type": "dir", "children": [
                            {"name": "main.rs", "type": "file"},
                            {"name": "splash.rs", "type": "file"},
                            {"name": "shell/", "type": "dir", "children": [
                                {"name": "mod.rs", "type": "file"},
                                {"name": "app.rs", "type": "file"},
                                {"name": "action.rs", "type": "file"},
                                {"name": "components/", "type": "dir", "children": [
                                    {"name": "chat.rs", "type": "file"},
                                    {"name": "editor.rs", "type": "file"},
                                    {"name": "file_tree.rs", "type": "file"},
                                    {"name": "graph.rs", "type": "file"},
                                    {"name": "pty_pane.rs", "type": "file"},
                                    {"name": "session_rail.rs", "type": "file"}
                                ]},
                                {"name": "client.rs", "type": "file"},
                                {"name": "daemon_boot.rs", "type": "file"},
                                {"name": "sessions.rs", "type": "file"},
                                {"name": "slash.rs", "type": "file"}
                            ]}
                        ]}
                    ]
                }),
                resolved: None,
            },
            // ── chart: keep provider latency ─────────────────────────────
            Turn::Component {
                id: "demo-chart".into(),
                kind: "chart".into(),
                props: serde_json::json!({
                    "title": "Provider latency (ms)",
                    "type": "line",
                    "series": [
                        {"label":"-9","value":12},{"label":"-8","value":18},
                        {"label":"-7","value":15},{"label":"-6","value":28},
                        {"label":"-5","value":34},{"label":"-4","value":21},
                        {"label":"-3","value":39},{"label":"-2","value":31},
                        {"label":"-1","value":48},{"label":"now","value":42}
                    ]
                }),
                resolved: None,
            },
            // ── progress: component projection coverage ──────────────────
            Turn::Component {
                id: "demo-progress".into(),
                kind: "progress".into(),
                props: serde_json::json!({
                    "label": "Component projection coverage",
                    "value": 11,
                    "max": 17
                }),
                resolved: None,
            },
            // ── confirm: interactive test ────────────────────────────────
            Turn::Component {
                id: "demo-confirm".into(),
                kind: "confirm".into(),
                props: serde_json::json!({
                    "title": "Land this branch?",
                    "body": "11 of 17 kinds projected.\n\
                             All 284 tests pass. Ready to rebase onto main.",
                    "confirm_label": "land it",
                    "cancel_label": "more work"
                }),
                resolved: None,
            },
        ]);
    }

    // ── prompt history: ↑/↓ recall ───────────────────────────────────────────

    /// Leave history-navigation mode (any edit or submit resets it).
    fn reset_history_nav(&mut self) {
        self.history_idx = None;
        self.draft.clear();
    }

    /// ↑ — walk one step back through history. Only fires when the composer is
    /// empty or already navigating, so it never hijacks an in-progress draft.
    fn history_prev(&mut self) {
        if self.history_idx.is_none() && !self.input.is_empty() {
            return; // non-history text in the composer — don't hijack ↑
        }
        if self.history.is_empty() {
            return;
        }
        let idx = match self.history_idx {
            None => {
                self.draft = self.input.clone(); // stash the (empty) draft
                self.history.len() - 1
            }
            Some(0) => 0, // already at the oldest entry — stay put
            Some(i) => i - 1,
        };
        self.history_idx = Some(idx);
        self.input = self.history.get(idx).unwrap_or("").to_string();
        self.cursor = None;
        self.menu_sel = 0;
    }

    /// ↓ — walk one step forward through history. Only fires while navigating;
    /// walking past the newest entry restores the stashed draft.
    fn history_next(&mut self) {
        let Some(i) = self.history_idx else {
            return; // not navigating — don't hijack ↓
        };
        if i + 1 < self.history.len() {
            self.history_idx = Some(i + 1);
            self.input = self.history.get(i + 1).unwrap_or("").to_string();
            self.cursor = None;
        } else {
            self.input = std::mem::take(&mut self.draft);
            self.cursor = None;
            self.history_idx = None;
        }
        self.menu_sel = 0;
    }

    // ── kill ring: ⌃U / ⌃K / ⌃Y ───────────────────────────────────────────────

    /// Push killed text onto the ring (newest last), capped at [`KILL_RING_CAP`].
    fn push_kill(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.kill_ring.push(text);
        if self.kill_ring.len() > KILL_RING_CAP {
            self.kill_ring.remove(0);
        }
    }

    /// ⌃U — kill from the start of the current line to the cursor onto the ring.
    fn kill_to_start(&mut self) {
        if self.input.is_empty() {
            return;
        }
        let c = self.cursor_byte();
        let line_start = self.input[..c].rfind('\n').map(|i| i + 1).unwrap_or(0);
        if line_start == c {
            return;
        }
        let killed = self.input[line_start..c].to_string();
        self.input.drain(line_start..c);
        self.push_kill(killed);
        self.cursor = (line_start < self.input.len()).then_some(line_start);
        self.reset_history_nav();
        self.menu_sel = 0;
    }

    /// ⌃K — kill from the cursor to the end of the current line. At end of
    /// buffer → no-op. At a non-final line end (cursor sits on `\n`) the
    /// newline is killed, joining the lines. Mid-line kills through end of
    /// line but preserves the newline.
    fn kill_to_end(&mut self) {
        if self.input.is_empty() {
            return;
        }
        let c = self.cursor_byte();
        if c == self.input.len() {
            return;
        } // at buffer end → no-op
        let line_end = self.input[c..]
            .find('\n')
            .map(|i| c + i)
            .unwrap_or(self.input.len());
        if c == line_end {
            // Cursor sits on a newline (non-final line). Kill the newline to join lines.
            let end = c + 1; // skip the '\n'
            let killed = self.input[c..end].to_string();
            self.input.drain(c..end);
            self.push_kill(killed);
        } else {
            let killed = self.input[c..line_end].to_string();
            self.input.drain(c..line_end);
            self.push_kill(killed);
        }
        if self.cursor.is_some_and(|cur| cur >= self.input.len()) {
            self.cursor = None;
        }
        self.reset_history_nav();
        self.menu_sel = 0;
    }

    /// ⌃Y — yank the newest kill at the cursor.
    fn yank(&mut self) {
        if let Some(kill) = self.kill_ring.last().cloned() {
            let c = self.cursor_byte();
            self.input.insert_str(c, &kill);
            let new_cursor = c + kill.len();
            self.cursor = if new_cursor == self.input.len() {
                None
            } else {
                Some(new_cursor)
            };
            self.reset_history_nav();
            self.menu_sel = 0;
        }
    }

    // ── cursor movement / helpers ──────────────────────────────────────────

    /// Effective byte offset of the cursor. `None` → input end.
    fn cursor_byte(&self) -> usize {
        self.cursor
            .map_or(self.input.len(), |c| c.min(self.input.len()))
    }

    /// Move the cursor one Unicode scalar to the left.
    fn cursor_left(&mut self) {
        let c = self.cursor_byte();
        if c > 0 {
            let mut prev = c - 1;
            while prev > 0 && !self.input.is_char_boundary(prev) {
                prev -= 1;
            }
            self.cursor = Some(prev);
        }
    }

    /// Move the cursor one Unicode scalar to the right.
    fn cursor_right(&mut self) {
        let c = self.cursor_byte();
        if c < self.input.len() {
            let mut next = c + 1;
            while next < self.input.len() && !self.input.is_char_boundary(next) {
                next += 1;
            }
            if next == self.input.len() {
                self.cursor = None;
            } else {
                self.cursor = Some(next);
            }
        }
    }

    /// Move the cursor to the start of the current line.
    fn cursor_line_start(&mut self) {
        let c = self.cursor_byte();
        let line_start = self.input[..c].rfind('\n').map(|i| i + 1).unwrap_or(0);
        if line_start != c {
            self.cursor = Some(line_start);
        }
    }

    /// Move the cursor to the end of the current line.
    fn cursor_line_end(&mut self) {
        let c = self.cursor_byte();
        let line_end = self.input[c..]
            .find('\n')
            .map(|i| c + i)
            .unwrap_or(self.input.len());
        if line_end == self.input.len() {
            self.cursor = None;
        } else {
            self.cursor = Some(line_end);
        }
    }

    /// Insert a `&str` at the cursor and advance past it. Leaves cursor at
    /// `None` when the insertion reaches the end.
    fn insert_at_cursor(&mut self, s: &str) {
        let c = self.cursor_byte();
        self.input.insert_str(c, s);
        let new_cursor = c + s.len();
        self.cursor = if new_cursor == self.input.len() {
            None
        } else {
            Some(new_cursor)
        };
    }

    // ── word-kill helper (⌃W) ──────────────────────────────────────────────

    /// Kill the word before the cursor onto the ring. Two-phase: first consume
    /// the trailing whitespace run, then the preceding non-whitespace word.
    /// Each phase uses its own reversed iterator so no char is lost at the
    /// phase boundary. Both phases step by whole UTF-8 scalars. The killed
    /// region includes trailing whitespace so yank reconstructs cleanly.
    fn kill_word_backward(&mut self) {
        let c = self.cursor_byte();
        if c == 0 {
            return;
        }
        // Phase 1: consume trailing whitespace run.
        let mut start = c;
        for ch in self.input[..c].chars().rev() {
            if ch.is_whitespace() {
                start -= ch.len_utf8();
            } else {
                break;
            }
        }
        // Phase 2: consume the preceding non-whitespace word.
        // Fresh iterator on the remaining prefix — no shared state with phase 1.
        for ch in self.input[..start].chars().rev() {
            if !ch.is_whitespace() {
                start -= ch.len_utf8();
            } else {
                break;
            }
        }
        if start == c {
            return;
        }
        let killed = self.input[start..c].to_string();
        self.input.drain(start..c);
        self.push_kill(killed);
        self.cursor = (start < self.input.len()).then_some(start);
        self.reset_history_nav();
        self.menu_sel = 0;
    }

    // ── ⌃R history search ──────────────────────────────────────────────────────

    /// History entries matching the current search query, best-first then newest-
    /// first, as indices into the history ring. Empty query matches everything.
    fn search_matches(&self) -> Vec<usize> {
        let Some(s) = self.search.as_ref() else {
            return Vec::new();
        };
        let mut scored: Vec<(usize, i32)> = self
            .history
            .entries()
            .iter()
            .enumerate()
            .filter_map(|(i, e)| slash::subseq_score(&s.query, e).map(|sc| (i, sc)))
            .collect();
        // Best score first; ties break to the newer entry (higher index).
        scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
        scored.into_iter().map(|(i, _)| i).collect()
    }

    /// Drive the ⌃R search overlay. Enter inserts the selection into the
    /// composer; Esc dismisses; ↑/↓ move the cursor; typing filters.
    fn handle_search_key(&mut self, key: KeyEvent) -> Option<Action> {
        let matches = self.search_matches();
        match key.code {
            KeyCode::Esc => self.search = None,
            KeyCode::Enter => {
                let sel = self.search.as_ref().map(|s| s.sel).unwrap_or(0);
                if let Some(&idx) = matches.get(sel) {
                    if let Some(entry) = self.history.get(idx) {
                        self.input = entry.to_string();
                        self.cursor = None;
                    }
                }
                self.search = None;
                self.reset_history_nav();
                self.menu_sel = 0;
            }
            KeyCode::Up => {
                if let Some(s) = self.search.as_mut() {
                    s.sel = s.sel.saturating_sub(1);
                }
            }
            KeyCode::Down => {
                if let Some(s) = self.search.as_mut() {
                    if !matches.is_empty() {
                        s.sel = (s.sel + 1).min(matches.len() - 1);
                    }
                }
            }
            KeyCode::Backspace => {
                if let Some(s) = self.search.as_mut() {
                    s.query.pop();
                    s.sel = 0;
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(s) = self.search.as_mut() {
                    s.query.push(c);
                    s.sel = 0;
                }
            }
            _ => {}
        }
        None
    }

    /// Replace the transcript with a resumed or synchronized session history.
    /// A synchronized fence is authoritative for everything before it; replay
    /// strictly after the fence re-establishes any newer active turn.
    pub fn load_history(&mut self, story: impl Into<Story>) {
        let story = story.into();
        self.reset_session_usage();
        self.reset_session_steer_state();
        self.turns = story.turns;
        self.older = story.older;
        self.calls_until = story.calls_until;
        self.md.clear();
        self.clear_tool_ui_state();
        self.pinned = story.pinned;
        self.pinned_visible = true;
        self.clear_answer_tracking();
        self.pending_submission_id = None;
        self.accepted_submission_id = None;
        self.accepted_turn_id = None;
        self.observed_turn_id = None;
        self.finished_while_awaiting_ack.clear();
        self.queued_prompts.clear();
        self.clear_queue_pause();
        self.last_wrapped_rows = None;
        self.last_viewport_rows = None;
        self.scroll_back = 0;
        self.busy = false;
        // Another session's reconnect says nothing about this one.
        self.retry_status = None;
        self.waiting_status = None;
        self.native_steps = Default::default();
    }

    /// Replace same-session history from a fenced authoritative snapshot while
    /// retaining follow-ups that never belonged to that snapshot. Session
    /// switches use `load_history` directly and intentionally drop this queue.
    pub fn load_synchronized_history(&mut self, story: impl Into<Story>) {
        let wait = self.provider_wait.take();
        let queued = std::mem::take(&mut self.queued_prompts);
        let queue_was_paused = self.queued_prompts_paused;
        let queue_pause_owner = self.queued_prompts_pause_owner;
        let queue_model_generation = self.queued_prompts_model_generation;
        self.load_history(story);
        self.provider_wait = wait;
        self.show_that_it_waits();
        self.queued_prompts = queued;
        self.queued_prompts_paused = queue_was_paused;
        self.queued_prompts_pause_owner = queue_pause_owner;
        self.queued_prompts_model_generation = queue_model_generation;
        self.turns
            .extend(self.queued_prompts.iter().cloned().map(Turn::Queued));
    }

    fn refresh_queue_pause(&mut self) {
        self.queued_prompts_paused = self.queued_prompts_pause_owner != QueuePauseOwner::None
            || self.queued_prompts_model_generation.is_some();
    }

    fn clear_queue_pause(&mut self) {
        self.queued_prompts_pause_owner = QueuePauseOwner::None;
        self.queued_prompts_model_generation = None;
        self.refresh_queue_pause();
    }

    fn clear_non_model_queue_pause(&mut self) {
        self.queued_prompts_pause_owner = QueuePauseOwner::None;
        self.refresh_queue_pause();
    }

    /// Abandon an exact model barrier when its unbound session mint definitely
    /// failed, before Chat restores the rejected root. No work is submitted.
    pub fn abandon_model_queued_prompt(&mut self, expected: u64) -> bool {
        if self.queued_prompts_model_generation != Some(expected) {
            return false;
        }
        self.queued_prompts_model_generation = None;
        self.refresh_queue_pause();
        true
    }

    /// Settle an exact failed model save without running queued work on the old
    /// authority. Convert ordinary/recovery ownership to an explicit terminal
    /// pause; a live interrupt/terminal owner already provides the stronger hold.
    pub fn fail_model_queued_prompt(&mut self, expected: u64) -> bool {
        if self.queued_prompts_model_generation != Some(expected) {
            return false;
        }
        self.queued_prompts_model_generation = None;
        if matches!(
            self.queued_prompts_pause_owner,
            QueuePauseOwner::None | QueuePauseOwner::Recovery
        ) {
            self.queued_prompts_pause_owner = QueuePauseOwner::Terminal;
        }
        self.refresh_queue_pause();
        true
    }

    /// A successful model save retires only its exact layered barrier. A later
    /// interrupt/terminal/recovery owner can keep the FIFO paused independently.
    pub fn release_model_queued_prompt(&mut self, expected: u64) -> Option<Action> {
        if self.queued_prompts_model_generation != Some(expected) {
            return None;
        }
        self.queued_prompts_model_generation = None;
        self.refresh_queue_pause();
        if self.queued_prompts_paused {
            None
        } else {
            self.submit_next_queued_prompt()
        }
    }

    /// A fenced activity/sync result may retire only uncertainty ownership or
    /// an ordinary unpaused FIFO. A layered model/terminal/interrupt barrier
    /// remains authoritative.
    pub fn release_recovered_queued_prompt(&mut self) -> Option<Action> {
        if !matches!(
            self.queued_prompts_pause_owner,
            QueuePauseOwner::None | QueuePauseOwner::Recovery
        ) {
            return None;
        }
        self.clear_non_model_queue_pause();
        if self.queued_prompts_paused {
            None
        } else {
            self.submit_next_queued_prompt()
        }
    }

    fn release_terminal_queued_prompt(&mut self) -> Option<Action> {
        if self.queued_prompts_pause_owner != QueuePauseOwner::Terminal {
            return None;
        }
        self.clear_non_model_queue_pause();
        if self.queued_prompts_paused {
            None
        } else {
            self.submit_next_queued_prompt()
        }
    }

    /// A fenced idle snapshot after a stop means no cancellable operation is
    /// left. Clear an empty interrupt owner, or convert it to a terminal pause so
    /// retained follow-ups have the documented empty-Enter recovery path.
    pub fn resolve_interrupt_after_idle_sync(&mut self) {
        if self.queued_prompts_pause_owner != QueuePauseOwner::Interrupt {
            return;
        }
        self.queued_prompts_pause_owner = if self.queued_prompts.is_empty() {
            QueuePauseOwner::None
        } else {
            QueuePauseOwner::Terminal
        };
        self.refresh_queue_pause();
    }

    pub fn paused_queued_prompt_count(&self) -> usize {
        if self.queued_prompts_paused {
            self.queued_prompts.len()
        } else {
            0
        }
    }

    fn pause_queued_prompts(&mut self, owner: QueuePauseOwner) {
        // Set the barrier even when the queue is empty: the operator may enter
        // a follow-up after requesting stop/model-switch but before the current
        // turn settles, and that later prompt must inherit the pause.
        self.queued_prompts_pause_owner = owner;
        self.refresh_queue_pause();
    }

    pub fn pause_queued_prompts_for_model(&mut self) -> u64 {
        self.queued_prompts_pause_generation = self.queued_prompts_pause_generation.wrapping_add(1);
        let generation = self.queued_prompts_pause_generation;
        // A model selection made after a terminal/interrupt/uncertainty outcome
        // is an explicit recovery action and supersedes that non-model owner.
        self.queued_prompts_pause_owner = QueuePauseOwner::None;
        self.queued_prompts_model_generation = Some(generation);
        self.refresh_queue_pause();
        generation
    }

    fn pause_queued_prompts_for_terminal(&mut self) {
        self.pause_queued_prompts(QueuePauseOwner::Terminal);
    }

    fn pause_queued_prompts_for_recovery(&mut self) {
        // A lost acknowledgement cannot undo stop intent or an observed
        // failed/cancelled terminal by making the queue auto-releasable.
        if !matches!(
            self.queued_prompts_pause_owner,
            QueuePauseOwner::Terminal | QueuePauseOwner::Interrupt
        ) {
            self.pause_queued_prompts(QueuePauseOwner::Recovery);
        }
    }

    fn pause_queued_prompts_for_interrupt(&mut self) {
        // A terminal event may beat HTTP acknowledgement. A later Esc cannot
        // downgrade that observed failure/cancellation into an unreleasable
        // pre-ACK interrupt owner.
        if self.queued_prompts_pause_owner != QueuePauseOwner::Terminal {
            self.pause_queued_prompts(QueuePauseOwner::Interrupt);
        }
    }

    /// Drain the composer into an `InterruptAndSend` action, recording history.
    fn take_interrupt_and_send(&mut self) -> Action {
        let prompt = self.input.trim().to_string();
        self.history.push(&prompt);
        self.reset_history_nav();
        self.input.clear();
        self.cursor = None;
        self.menu_sel = 0;
        self.mention_sel = 0;
        self.scroll_back = 0;
        Action::InterruptAndSend { prompt }
    }

    /// Record the interrupted-then-sent turn and start the replacement
    /// submission. Existing queued prompts stay queued and visible.
    pub fn begin_interrupt_send_submission(&mut self, prompt: String) -> Action {
        match self.turns.last_mut() {
            Some(last @ Turn::Interrupted) => *last = Turn::InterruptedSent(prompt.clone()),
            _ => self.turns.push(Turn::InterruptedSent(prompt.clone())),
        }
        self.turns.push(Turn::User(prompt.clone()));
        self.clear_non_model_queue_pause();
        self.busy = true;
        self.scroll_back = 0;
        self.next_submission_id = self.next_submission_id.wrapping_add(1);
        let submission_id = self.next_submission_id;
        self.pending_submission_id = Some(submission_id);
        self.observed_turn_id = None;
        Action::SubmitPrompt {
            submission_id,
            prompt,
        }
    }

    fn discard_queued_prompts(&mut self) -> usize {
        let count = self.queued_prompts.len();
        self.queued_prompts.clear();
        // Stop owns the visible FIFO and non-model control layer, not a
        // separately pending model commit. Preserve that exact generation so a
        // future prompt still waits for durable model authority.
        self.clear_non_model_queue_pause();
        self.turns.retain(|turn| !matches!(turn, Turn::Queued(_)));
        count
    }

    /// Current turn generation used to correlate async `SteerFinished`
    /// responses with the turn they were sent for.
    pub fn steer_turn_generation(&self) -> u64 {
        self.steer_turn_generation
    }

    /// Clear steer correlation state when the visible session binding changes
    /// so early delivery events cannot leak across bindings and superseded
    /// steers cannot stay pending.
    pub(crate) fn reset_session_steer_state(&mut self) {
        self.early_delivered_steer_ids.clear();
        self.shown_delivered_steer_ids.clear();
        self.steer_turn_generation = self.steer_turn_generation.wrapping_add(1);
    }

    /// Mark the pending steer line with `steer_id` delivered. If delivery
    /// arrives for an id with no row (a steer sent by another client, or one
    /// that beat our own `SteerFinished`), add a delivered row with the
    /// event's `text` and retain the id (bounded and scoped to the current
    /// session binding/turn) so our own acceptance does not add a second row.
    /// An id already shown is never added again, including on replay.
    fn mark_steer_delivered(&mut self, steer_id: &str, text: &str) {
        const MAX_EARLY_DELIVERED_STEERS: usize = 64;
        let mut matched = false;
        for turn in &mut self.turns {
            if let Turn::Steer {
                steer_id: id,
                pending,
                ..
            } = turn
            {
                if id == steer_id {
                    *pending = false;
                    matched = true;
                }
            }
        }
        if matched
            || self
                .shown_delivered_steer_ids
                .iter()
                .any(|id| id == steer_id)
        {
            return;
        }
        if self.shown_delivered_steer_ids.len() >= MAX_EARLY_DELIVERED_STEERS {
            self.shown_delivered_steer_ids.pop_front();
        }
        self.shown_delivered_steer_ids
            .push_back(steer_id.to_owned());
        if self.early_delivered_steer_ids.len() >= MAX_EARLY_DELIVERED_STEERS {
            self.early_delivered_steer_ids.pop_front();
        }
        self.early_delivered_steer_ids
            .push_back(steer_id.to_owned());
        self.turns.push(Turn::Steer {
            steer_id: steer_id.to_owned(),
            text: text.to_owned(),
            pending: false,
        });
        self.scroll_back = 0;
    }

    fn take_early_delivered_steer(&mut self, steer_id: &str) -> bool {
        if let Some(pos) = self
            .early_delivered_steer_ids
            .iter()
            .position(|id| id == steer_id)
        {
            self.early_delivered_steer_ids.remove(pos);
            true
        } else {
            false
        }
    }

    /// Drop the pending styling from every steer line still pending, discard
    /// early delivery ids from the settled turn, and advance the steer turn
    /// generation so late responses for this turn cannot mark pending against
    /// a successor turn.
    fn settle_pending_steers(&mut self) {
        for turn in &mut self.turns {
            if let Turn::Steer { pending, .. } = turn {
                *pending = false;
            }
        }
        self.early_delivered_steer_ids.clear();
        self.steer_turn_generation = self.steer_turn_generation.wrapping_add(1);
    }

    /// Apply the daemon's answer to a steer of `text` sent under
    /// `turn_generation`. Returns the status line text and, when a fallback
    /// lands on an idle chat, the submission that runs the text now instead of
    /// leaving it stranded in the queue.
    pub fn apply_steer_result(
        &mut self,
        text: String,
        result: &Result<String, SteerError>,
        turn_generation: u64,
    ) -> (String, Option<Action>) {
        match steer_outcome(result) {
            SteerOutcome::Pending { steer_id } => {
                let already_delivered = self.take_early_delivered_steer(&steer_id);
                // The delivery event may already have added this row.
                let mut existing = false;
                for turn in &mut self.turns {
                    if let Turn::Steer {
                        steer_id: id,
                        pending,
                        ..
                    } = turn
                    {
                        if *id == steer_id {
                            *pending = false;
                            existing = true;
                        }
                    }
                }
                if existing {
                    return ("steering sent".into(), None);
                }
                let pending = !already_delivered
                    && self.busy
                    && turn_generation == self.steer_turn_generation;
                self.turns.push(Turn::Steer {
                    steer_id,
                    text,
                    pending,
                });
                self.scroll_back = 0;
                ("steering sent".into(), None)
            }
            SteerOutcome::Queue => {
                self.turns.push(Turn::Queued(text.clone()));
                self.queued_prompts.push_back(text);
                self.scroll_back = 0;
                let submitted = self.submit_next_queued_prompt();
                let status = if submitted.is_some() {
                    "steer unavailable · sent as the next turn"
                } else {
                    "steer unavailable · queued for after the turn"
                };
                (status.into(), submitted)
            }
            SteerOutcome::KeepInComposer => {
                self.input = if self.input.is_empty() {
                    text
                } else {
                    format!("{text}\n{}", self.input)
                };
                self.cursor = None;
                self.reset_history_nav();
                let status = match result {
                    Err(SteerError::TooLong) => {
                        "steer too long for the daemon · kept in the composer"
                    }
                    _ => "daemon rejected the steer · kept in the composer",
                };
                (status.into(), None)
            }
        }
    }

    fn submit_next_queued_prompt(&mut self) -> Option<Action> {
        if self.busy || self.queued_prompts_paused || self.waits_for().is_some() {
            return None;
        }
        let prompt = self.queued_prompts.pop_front()?;
        match self
            .turns
            .iter_mut()
            .find(|turn| matches!(turn, Turn::Queued(text) if text == &prompt))
        {
            Some(queued) => *queued = Turn::User(prompt.clone()),
            // A prompt that runs must always show: never submit one silently.
            None => self.turns.push(Turn::User(prompt.clone())),
        }
        self.next_submission_id = self.next_submission_id.wrapping_add(1);
        let submission_id = self.next_submission_id;
        self.pending_submission_id = Some(submission_id);
        self.observed_turn_id = None;
        self.busy = true;
        Some(Action::SubmitPrompt {
            submission_id,
            prompt,
        })
    }

    fn rollback_optimistic_user(&mut self, submission_id: u64, prompt: &str) -> bool {
        if self.pending_submission_id != Some(submission_id) {
            return false;
        }
        self.pending_submission_id = None;
        self.accepted_submission_id = None;
        self.accepted_turn_id = None;
        self.finished_while_awaiting_ack.clear();
        if let Some(index) = self
            .turns
            .iter()
            .rposition(|turn| matches!(turn, Turn::User(text) if text == prompt))
        {
            self.turns.remove(index);
        }
        true
    }

    pub fn transcript_row_for_screen(&self, screen_row: u16) -> Option<usize> {
        (screen_row >= self.transcript_rect.y && screen_row < self.transcript_rect.bottom())
            .then(|| self.transcript_top + usize::from(screen_row - self.transcript_rect.y))
    }

    /// Map a screen row to the nearest stable transcript row. Selection starts
    /// and drags are pane-scoped, so they may land on chat chrome or the composer;
    /// those positions saturate at the transcript's first/last visible row rather
    /// than falling back to an unrelated screen-relative row.
    pub fn nearest_transcript_row(&self, screen_row: u16) -> Option<usize> {
        (self.transcript_rect.height > 0).then(|| {
            let row = screen_row.clamp(
                self.transcript_rect.y,
                self.transcript_rect.bottom().saturating_sub(1),
            );
            self.transcript_top + usize::from(row - self.transcript_rect.y)
        })
    }

    fn push_assistant(&mut self, delta: &str) {
        match self.turns.last_mut() {
            Some(Turn::Assistant(s)) => s.push_str(delta),
            _ => self.turns.push(Turn::Assistant(delta.to_string())),
        }
    }

    fn push_thinking(&mut self, delta: &str) {
        match self.turns.last_mut() {
            Some(Turn::Thinking(s)) => s.push_str(delta),
            _ => self.turns.push(Turn::Thinking(delta.to_string())),
        }
    }

    fn tool_by_id(&mut self, id: &ToolCallId) -> Option<&mut Turn> {
        self.turns
            .iter_mut()
            .rev()
            .find(|t| matches!(t, Turn::Tool { id: tid, .. } if tid == id))
    }

    fn tool_group_root(&self, id: &ToolCallId) -> Option<ToolCallId> {
        tool_groups(&self.turns)
            .into_iter()
            .filter(|group| group.tool_indices.len() > 1)
            .find(|group| {
                group.tool_indices.iter().any(|index| {
                    matches!(&self.turns[*index], Turn::Tool { id: tool_id, .. } if tool_id == id)
                })
            })
            .map(|group| group.root)
    }

    fn focus_drawer(&mut self, id: ToolCallId) {
        if let Some(root) = self.tool_group_root(&id) {
            self.expanded_tool_groups.insert(root.0);
        }
        self.focused_drawer = Some(id);
    }

    /// All tool-call ids in transcript order — the Alt-↑/↓ traversal sequence.
    fn drawer_ids(&self) -> Vec<ToolCallId> {
        self.turns
            .iter()
            .filter_map(|t| match t {
                Turn::Tool { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect()
    }

    /// Alt-↓ — focus the next tool drawer in transcript order, wrapping from
    /// the last back to the first. Focusing a nested drawer reveals its group.
    fn drawer_focus_next(&mut self) {
        let ids = self.drawer_ids();
        if ids.is_empty() {
            return;
        }
        let next = match &self.focused_drawer {
            None => 0,
            Some(cur) => ids
                .iter()
                .position(|i| i == cur)
                .map(|p| (p + 1) % ids.len())
                .unwrap_or(0),
        };
        self.focus_drawer(ids[next].clone());
    }

    /// Alt-↑ — focus the previous tool drawer in transcript order, wrapping
    /// from the first back to the last. With no current focus, start at the
    /// newest tool and reveal its group.
    fn drawer_focus_prev(&mut self) {
        let ids = self.drawer_ids();
        if ids.is_empty() {
            return;
        }
        let prev = match &self.focused_drawer {
            None => ids.len() - 1,
            Some(cur) => ids
                .iter()
                .position(|i| i == cur)
                .map(|p| (p + ids.len() - 1) % ids.len())
                .unwrap_or(ids.len() - 1),
        };
        self.focus_drawer(ids[prev].clone());
    }

    /// Alt-Space / Alt-Enter — flip the focused drawer's local open state.
    /// No-op when nothing is focused (global ⌃O is a separate control).
    fn toggle_focused_drawer(&mut self) {
        if let Some(id) = self.focused_drawer.clone() {
            self.toggle_drawer(&id);
        }
    }

    /// Flip one drawer's local `expanded` state by call id. Opening a nested
    /// drawer also reveals its parent group so keyboard actions are never hidden.
    fn toggle_drawer(&mut self, id: &ToolCallId) {
        let root = self.tool_group_root(id);
        let opened = if let Some(Turn::Tool { expanded, .. }) = self.tool_by_id(id) {
            *expanded = !*expanded;
            *expanded
        } else {
            false
        };
        if opened {
            if let Some(root) = root {
                self.expanded_tool_groups.insert(root.0);
            }
        }
    }

    fn toggle_tool_group(&mut self, id: &ToolCallId) {
        if !self.expanded_tool_groups.remove(&id.0) {
            self.expanded_tool_groups.insert(id.0);
        }
    }

    fn clear_tool_ui_state(&mut self) {
        self.expanded_tool_groups.clear();
        self.focused_drawer = None;
        self.drawer_hits.clear();
        self.pending_drawer_click = None;
    }

    /// Whether any composer overlay — the ⌃R history search, the `/` command
    /// palette, or the `@` mention picker — is currently painted over the
    /// transcript. Mouse drawer hit-handling is suppressed while one is up:
    /// overlay rows cover transcript rows, and a click there must not fall
    /// through to the hidden drawer header underneath.
    fn overlay_active(&self) -> bool {
        self.search.is_some()
            || self.denial.is_some()
            || !self.slash_matches().is_empty()
            || self.mention_query().is_some()
    }

    /// Fold an `advisor` extension event into an [`Turn::Advisor`]. Tolerates
    /// missing fields (sensible defaults), skips empty notes, and never panics
    /// on a malformed payload.
    fn push_advisor(&mut self, payload: &serde_json::Value) {
        let note = payload.get("note").and_then(|v| v.as_str()).unwrap_or("");
        if note.trim().is_empty() {
            return;
        }
        let severity = payload
            .get("severity")
            .and_then(|v| v.as_str())
            .unwrap_or("info")
            .to_string();
        let model = payload
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        self.turns.push(Turn::Advisor {
            note: note.to_string(),
            severity,
            model,
        });
    }

    /// The approval cards that still wait, oldest first.
    fn waiting_permissions(&self) -> Vec<PermissionId> {
        self.turns
            .iter()
            .filter_map(|t| match t {
                Turn::Permission {
                    permission_id,
                    resolved: None,
                    ..
                } => Some(*permission_id),
                _ => None,
            })
            .collect()
    }

    /// ⌃Y, ⌃R or ⌃N while approvals wait. With [`Self::denial_key`] this is the
    /// only place that says a person decided.
    fn press_approval(&mut self, waiting: &[PermissionId], choice: Choice) -> Option<Action> {
        match self.approvals.press(waiting, choice) {
            Press::Answer(permission_id) => {
                let decision = match choice {
                    Choice::Allow => PermissionDecision::Allow,
                    Choice::AllowAll => PermissionDecision::AllowSession,
                    Choice::Deny => {
                        let tool = self.turns.iter().find_map(|turn| match turn {
                            Turn::Permission {
                                permission_id: id,
                                tool,
                                ..
                            } if *id == permission_id => Some(tool),
                            _ => None,
                        })?;
                        self.denial = Some(Denial::new(permission_id, tool));
                        return None;
                    }
                };
                Some(Action::PermissionDecided {
                    permission_id,
                    decision,
                    by_person: true,
                })
            }
            Press::OnlyOnce => Some(Action::Status(
                "this call can only be allowed once, with Ctrl-Y".into(),
            )),
            Press::Show(row) => {
                let wrapped = self.last_wrapped_rows.unwrap_or_default();
                let viewport = self.last_viewport_rows.unwrap_or_default();
                self.scroll_back = wrapped.saturating_sub(viewport.into()).saturating_sub(row);
                None
            }
            Press::Wait => Some(Action::Status(
                "read the call first, then press the key again".into(),
            )),
        }
    }

    fn denial_waits(&self) -> bool {
        let waiting = self.waiting_permissions();
        let denial = self.denial.as_ref();
        denial.is_some_and(|denial| waiting.contains(&denial.permission_id))
    }

    /// The question of an open denial can be answered elsewhere. Then the line
    /// goes, unless somebody is typing: the rest would land in the composer.
    fn drop_idle_denial(&mut self) {
        if !self.denial_waits() {
            self.denial.take_if(|denial| denial.is_empty());
        }
    }

    fn denial_key(&mut self, key: KeyEvent) -> Option<Action> {
        let waits = self.denial_waits();
        let denial = self.denial.as_mut()?;
        let decision = match denial.key(key) {
            Typed::More => return None,
            Typed::Back => None,
            Typed::No(decision) => Some(decision),
        };
        let permission_id = denial.permission_id;
        self.denial = None;
        Some(Action::PermissionDecided {
            permission_id,
            decision: decision.filter(|_| waits)?,
            by_person: true,
        })
    }

    #[cfg(test)]
    pub(crate) fn reading_time_passes(&mut self) {
        self.approvals.reading_time_passes();
    }

    /// The last frame did not show the transcript, or something covered it.
    pub(crate) fn forget_shown_approvals(&mut self) {
        self.approvals = ApprovalCards::default();
    }

    fn show_permission(
        &mut self,
        permission_id: PermissionId,
        request_id: Option<RequestId>,
        tool: &str,
        reason: &str,
        args: &serde_json::Value,
        can_always_allow: bool,
    ) {
        if self.turns.iter().any(|turn| {
            matches!(turn, Turn::Permission { permission_id: id, .. } if *id == permission_id)
        }) {
            return;
        }
        let folder = request_id.and_then(|turn| self.turn_folders.get(&turn));
        let mut card = permission_card(tool, args, folder.map(String::as_str));
        self.turns.push(Turn::Permission {
            permission_id,
            request_id,
            tool: tool.to_owned(),
            does: card.title.take().unwrap_or_else(|| reason.to_owned()),
            card,
            can_always_allow,
            resolved: None,
        });
    }

    fn resolve_permission(&mut self, id: PermissionId, allowed: bool, answer: String) {
        for t in self.turns.iter_mut().rev() {
            if let Turn::Permission {
                permission_id,
                resolved,
                ..
            } = t
            {
                if *permission_id == id {
                    *resolved = Some((allowed, answer));
                    return;
                }
            }
        }
    }

    /// The ranked command palette for the current composer text, or empty when
    /// the composer isn't in `/`-command mode. Active only when the input starts
    /// with `/` and the query (everything after it) has no whitespace — so a
    /// normal message that merely mentions a slash never triggers the menu.
    fn slash_matches(&self) -> Vec<PaletteCommand> {
        let Some(q) = self.input.strip_prefix('/') else {
            return Vec::new();
        };
        if q.contains(char::is_whitespace) {
            return Vec::new();
        }
        let mut matches: Vec<_> = slash::filter(q)
            .into_iter()
            .map(|(c, score)| {
                (
                    PaletteCommand {
                        name: c.name.into(),
                        desc: c.desc.into(),
                        group: c.group,
                    },
                    score,
                )
            })
            .collect();
        matches.extend(
            self.project_commands
                .commands
                .iter()
                .filter(|c| !slash::is_command(&c.name))
                .filter_map(|c| {
                    slash::subseq_score(q, c.name.trim_start_matches('/')).map(|score| {
                        (
                            PaletteCommand {
                                name: c.name.clone(),
                                desc: sanitize_line(&format!("{} · {}", c.description, c.source)),
                                group: "project",
                            },
                            score,
                        )
                    })
                }),
        );
        if !q.is_empty() {
            matches.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| a.0.name.len().cmp(&b.0.name.len()))
                    .then_with(|| a.0.name.cmp(&b.0.name))
            });
        }
        matches.into_iter().map(|(command, _)| command).collect()
    }

    /// Show one line that nobody in the chat has said.
    pub(crate) fn push_line(&mut self, line: &str) {
        self.turns.push(Turn::Notice(sanitize_line(line)));
    }

    #[cfg(test)]
    pub(crate) fn last_line_for_test(&self) -> Option<&str> {
        match self.turns.last() {
            Some(Turn::Notice(line)) => Some(line),
            _ => None,
        }
    }

    pub fn set_project_commands(&mut self, catalog: ocean_agent_sdk::ProjectCommandCatalog) {
        for diagnostic in &catalog.diagnostics {
            self.push_line(diagnostic);
        }
        self.project_commands = catalog;
    }

    /// Whether Tab should route to the composer instead of cycling focus — true
    /// when the `/` palette or `@` mention picker is open (both handle Tab for
    /// completion, but app.rs swallows it for focus-cycling first), or while
    /// busy with non-empty composer text so Tab queues the follow-up.
    pub fn wants_tab(&self) -> bool {
        if self.denial.is_some() {
            return true;
        }
        // `/` palette: open only while something matches. With no match there
        // is nothing to complete, and claiming Tab would just swallow it.
        if !self.slash_matches().is_empty() {
            return true;
        }
        // `@` mention picker: the cursor-relative token starts with `@`.
        if self.mention_query().is_some() {
            return true;
        }
        (self.busy || self.queued_prompts_paused) && !self.input.trim().is_empty()
    }

    /// Whether a turn is currently streaming (submit → TurnFinished). Busy
    /// alone never drives repaints: streamed text and tool progress arrive as
    /// actions, and the busy status row is static text.
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn clear_input(&mut self) -> bool {
        if self.input.is_empty() {
            return false;
        }
        self.input.clear();
        self.cursor = None;
        self.history_idx = None;
        self.menu_sel = 0;
        self.mention_sel = 0;
        true
    }

    pub fn has_pending_submission(&self, submission_id: u64) -> bool {
        self.pending_submission_id == Some(submission_id)
    }

    pub fn has_pending_turn_submission(&self) -> bool {
        self.pending_submission_id.is_some()
    }

    pub fn turn_finished_resolves_activity(&self, turn_id: AgentTurnId) -> bool {
        if self.pending_submission_id.is_some() {
            self.accepted_turn_id == Some(turn_id)
        } else {
            self.observed_turn_id.is_none_or(|active| active == turn_id)
        }
    }

    pub fn acceptance_already_finished(&self, submission_id: u64, turn_id: AgentTurnId) -> bool {
        self.pending_submission_id == Some(submission_id)
            && self
                .finished_while_awaiting_ack
                .iter()
                .any(|(finished_id, _)| *finished_id == turn_id)
    }

    pub fn has_newer_active_observed_turn(&self, turn_id: AgentTurnId) -> bool {
        self.observed_turn_id.is_some_and(|observed| {
            observed != turn_id
                && !self
                    .finished_while_awaiting_ack
                    .iter()
                    .any(|(finished_id, _)| *finished_id == observed)
        })
    }

    #[cfg(test)]
    pub fn seed_pending_submission_for_test(&mut self, submission_id: u64) {
        self.pending_submission_id = Some(submission_id);
        self.busy = true;
    }

    #[cfg(test)]
    pub fn seed_queued_prompt_for_test(&mut self, prompt: &str) {
        self.queued_prompts.push_back(prompt.to_string());
        self.turns.push(Turn::Queued(prompt.to_string()));
    }

    /// Adopt authoritative knowledge that the bound session already has an
    /// active operation. Used by the resume probe before this TUI necessarily
    /// observes that turn's historical `TurnStarted` event.
    pub fn adopt_active_turn(&mut self) {
        self.busy = true;
    }

    /// Live activity for the bottom status row, derived from transcript state
    /// (never an action-driven copy, so it cannot go stale): the newest
    /// running tool's name while one runs, `working` for a busy turn between
    /// tools, the number of steps while a native CLI works, `None` when idle. Gated on `busy` — `TurnFinished` clears the
    /// flag without rewriting every `ToolStatus::Running`, so an unguarded
    /// transcript scan could leak a dead tool as live activity.
    pub fn activity(&self) -> Option<&str> {
        if !self.busy {
            return None;
        }
        // A reconnect outranks both a running tool and the generic fallback: it
        // is the only one of the three that explains why nothing is happening.
        // This is the line that used to read "working" for minutes on a
        // degraded link while the daemon quietly burned its retry budget.
        if let Some(retry) = self.retry_status.as_deref() {
            return Some(retry);
        }
        // A local model's queue wait is the next most useful explanation for a
        // quiet turn; it has no tool to name yet.
        if let Some(waiting) = self.waiting_status.as_deref() {
            return Some(waiting);
        }
        if let Some(steps) = self.native_steps.line() {
            return Some(steps);
        }
        self.turns
            .iter()
            .rev()
            .find_map(|t| match t {
                Turn::Tool {
                    name,
                    status: ToolStatus::Running,
                    ..
                } => Some(name.as_str()),
                _ => None,
            })
            .or(Some("working"))
    }

    /// Whether the clocks of running calls would show something else at `now_ms` than
    /// they did when last painted.
    pub fn clock_moved(&self, now_ms: u64) -> bool {
        clock_text(&self.turns, self.busy, now_ms) != self.painted_clock
    }

    /// Last finished turn's tokens/sec for the status row. `None` until a
    /// turn completes or when the daemon reported no rate.
    pub fn tok_per_s(&self) -> Option<f64> {
        self.last_tok_per_s
    }

    /// Last finished turn's authoritative provider-reported token total.
    pub fn provider_footprint(&self) -> Option<u64> {
        self.last_provider_footprint
    }

    /// Clear per-session terminal usage when the visible transcript binding is
    /// replaced. Usage is not hydrated from history, so carrying it over would
    /// attribute the previous session's last turn to the new one.
    pub(crate) fn reset_session_usage(&mut self) {
        self.last_tok_per_s = None;
        self.last_provider_footprint = None;
        self.provider_wait = None;
    }

    /// The model driving turns (the header pill), for the status bar. `None`
    /// until the first `TurnStarted` names it.
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// Newest image path referenced anywhere in the transcript (user or
    /// assistant text), for the bare `/image` viewer. Scans turns newest-first,
    /// then lines within a turn newest-first. Uses the same `![](path)` parse
    /// as the markdown card so what shows as an image is what `/image` opens.
    pub fn latest_image(&self) -> Option<String> {
        self.turns.iter().rev().find_map(|t| {
            let text = match t {
                Turn::Assistant(s) | Turn::User(s) => s.as_str(),
                _ => return None,
            };
            text.lines().rev().find_map(|l| {
                crate::shell::markdown::parse_image_ref(l.trim_start()).map(|(_, p)| p)
            })
        })
    }

    /// Whether tool/diff cards render fully expanded (the ⌃O toggle). Exposed
    /// for the settings overlay.
    pub fn tools_expanded(&self) -> bool {
        self.tools_expanded
    }

    /// Flip the ⌃O expand toggle from outside (settings overlay row).
    pub fn toggle_tools_expanded(&mut self) {
        self.tools_expanded = !self.tools_expanded;
    }

    // ── `@` file mentions ────────────────────────────────────────────────────

    /// Point `@`-mentions and repo-local documentation links at a project root.
    /// Invalidates the file index when the root actually changes (the app calls
    /// this on every project re-root).
    pub fn set_mention_root(&mut self, root: std::path::PathBuf) {
        if self.mention_root.as_deref() != Some(root.as_path()) {
            self.mention_root = Some(root);
            self.mention_index = None; // rescan lazily on next `@`
            self.link_hits.clear(); // next draw rebuilds against the new root
            self.pending_link_click = None;
        }
    }

    /// The active `@` mention in the composer: the trailing token, when it
    /// starts with `@`. Returns (byte offset of the `@`, query after it).
    /// Token = everything after the last whitespace, so `fix @src/ma` matches
    /// and `email me a@b.com` does not (the `@` must LEAD the token).
    /// Token = whitespace-delimited word containing the character immediately
    /// left of the cursor (`cursor_byte()`). Cursor at 0 closes the picker
    /// (nothing left of the caret to match). Returns `(at, end, query)` where
    /// `at..end` is the byte range of the `@` token (exclusive end) and
    /// `query` is the text after the `@` sigil.
    fn mention_query(&self) -> Option<(usize, usize, &str)> {
        let cursor = self.cursor_byte();
        if cursor == 0 {
            return None;
        }
        // Walk back from just left of cursor to find the last whitespace,
        // then skip past it — that's where this token starts.
        let start = self.input[..cursor]
            .char_indices()
            .rev()
            .find(|(_, ch)| ch.is_whitespace())
            .map(|(i, ch)| i + ch.len_utf8())
            .unwrap_or(0);
        // Walk forward from cursor to find the next whitespace — that's
        // where this token ends.
        let end = self.input[cursor..]
            .char_indices()
            .find(|(_, ch)| ch.is_whitespace())
            .map(|(i, _)| cursor + i)
            .unwrap_or(self.input.len());
        let token = &self.input[start..end];
        token.starts_with('@').then(|| (start, end, &token[1..]))
    }

    /// Ranked file matches for the current `@` query (empty when not in mention
    /// mode). Scans the project lazily on first use.
    fn mention_matches(&mut self) -> Vec<String> {
        let Some((_, _, query)) = self.mention_query() else {
            return Vec::new();
        };
        let query = query.to_string();
        if self.mention_index.is_none() {
            let root = self
                .mention_root
                .clone()
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            self.mention_index = Some(crate::shell::mentions::scan(&root));
        }
        let index = self.mention_index.as_deref().unwrap_or(&[]);
        crate::shell::mentions::filter(index, &query, 8)
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// Replace the active `@token` with the picked path, preserving any text
    /// and whitespace that follows it. Cursor lands after the suffix's leading
    /// whitespace so the next keystroke inserts before its content; when the
    /// completion ends the buffer, one trailing space is appended and cursor
    /// normalizes to `None`.
    fn insert_mention(&mut self, path: &str) {
        if let Some((at, end, _)) = self.mention_query() {
            let suffix = self.input[end..].to_string();
            self.input.truncate(at);
            self.input.push('@');
            self.input.push_str(path);
            if suffix.is_empty() {
                self.input.push(' ');
                self.cursor = None;
            } else {
                let leading_whitespace = suffix
                    .chars()
                    .take_while(|ch| ch.is_whitespace())
                    .map(char::len_utf8)
                    .sum::<usize>();
                let cursor_pos = self.input.len() + leading_whitespace;
                self.input.push_str(&suffix);
                self.cursor = (cursor_pos < self.input.len()).then_some(cursor_pos);
            }
            self.mention_sel = 0;
        }
    }

    fn login_target(args: &str) -> Result<LoginTarget, String> {
        const USAGE: &str = "usage: /login [claude|codex|chatgpt] [label]";
        let mut parts = args.split_whitespace();
        let provider = parts.next().unwrap_or("claude").to_ascii_lowercase();
        let account = parts.next().map(str::to_string);
        if parts.next().is_some()
            || account
                .as_deref()
                .is_some_and(|label| !ocean_oauth::valid_account_label(label))
        {
            return Err(USAGE.into());
        }
        match provider.as_str() {
            "claude" | "claude-code" | "anthropic" => Ok(LoginTarget::Claude(account)),
            "codex" | "openai-codex" | "openai" => Ok(LoginTarget::Codex(account)),
            "chatgpt" | "openai-chatgpt" => Ok(LoginTarget::ChatGptPlan(account)),
            _ => Err(USAGE.into()),
        }
    }

    /// Subscription CLIs that own their own sign-in: `/login grok` cannot start
    /// a browser flow, so answer with the CLI's command instead of a usage error.
    fn cli_login_hint(args: &str) -> Option<&'static str> {
        match args.trim().to_ascii_lowercase().as_str() {
            "grok" | "xai" => Some("Grok signs in through its own CLI — run `grok login` in a terminal, then /providers"),
            "antigravity" | "agy" | "gemini-cli" => {
                Some("Antigravity signs in through its own CLI — run `agy login` in a terminal, then /providers")
            }
            _ => None,
        }
    }

    fn parse_thinking(args: &str) -> Result<Option<ThinkingLevel>, String> {
        let level = args.trim().to_ascii_lowercase();
        let name = match level.as_str() {
            "default" | "auto" | "daemon" => return Ok(None),
            "none" => "off",
            "min" => "minimal",
            "med" => "medium",
            "x-high" | "extra-high" => "xhigh",
            name => name,
        };
        ThinkingLevel::from_name(name)
            .map(Some)
            .ok_or_else(|| "usage: /thinking default|off|minimal|low|medium|high|xhigh|max".into())
    }

    /// Execute a slash command by name, with any trailing `args` (empty for a
    /// palette pick; the tail of a typed `/name args` line otherwise). Clears
    /// the composer, then either mutates the transcript locally (`/clear`,
    /// `/help`) or emits an [`Action`]. Pane focus rides [`Action::Navigate`];
    /// chat never reaches into the app's Focus/Center.
    fn run_slash(&mut self, name: &str, args: &str) -> Option<Action> {
        if !slash::is_command(name)
            && self
                .project_commands
                .commands
                .iter()
                .any(|c| c.name == name)
        {
            if self.busy || self.queued_prompts_paused {
                return Some(Action::Status(
                    "project commands require an idle turn".into(),
                ));
            }
            let prompt = if args.is_empty() {
                name.to_owned()
            } else {
                format!("{name} {args}")
            };
            let intent = ocean_agent_sdk::ProjectCommandIntent {
                root: self.project_commands.root.clone(),
                name: name.into(),
                arguments: args.into(),
            };
            self.input.clear();
            self.cursor = None;
            self.menu_sel = 0;
            self.history.push(&prompt);
            self.reset_history_nav();
            self.scroll_back = 0;
            self.turns.push(Turn::User(prompt.clone()));
            self.busy = true;
            self.next_submission_id = self.next_submission_id.wrapping_add(1);
            let submission_id = self.next_submission_id;
            self.pending_submission_id = Some(submission_id);
            self.observed_turn_id = None;
            self.project_command_submission = Some(submission_id);
            return Some(Action::SubmitProjectCommand {
                submission_id,
                prompt,
                intent,
            });
        }
        self.input.clear();
        self.cursor = None;
        self.menu_sel = 0;
        let args = args.trim();
        match name {
            "/quit" => Some(Action::Quit),
            "/now" => Some(Action::ProviderWait(WaitAction::Start(None))),
            "/restart" => Some(Action::Restart),
            "/stop" | "/abort" if !args.is_empty() => Some(Action::StopHelper(args.into())),
            "/stop" | "/abort" => {
                let cleared = self.discard_queued_prompts();
                if self.busy {
                    self.pause_queued_prompts_for_interrupt();
                    Some(Action::InterruptTurn)
                } else if let Some(cancel) = self.cancel_wait() {
                    Some(cancel)
                } else if cleared == 0 {
                    Some(Action::StopJobs(None))
                } else {
                    let stopped = format!("stopped · {cleared} queued message(s) cleared");
                    Some(Action::Status(stopped))
                }
            }
            "/clear" => {
                if self.busy {
                    // Clearing the view does not end a running turn. Dropping
                    // `busy` here disarmed `/stop` and Esc while the daemon
                    // kept executing tools. The turn also keeps the rows it
                    // still acts through: queued follow-ups, whose rows are the
                    // only on-screen form of the FIFO, and an approval card
                    // that is still waiting for its key.
                    self.turns.retain(|turn| {
                        matches!(
                            turn,
                            Turn::Queued(_) | Turn::Permission { resolved: None, .. }
                        )
                    });
                } else {
                    self.turns.clear();
                    self.queued_prompts.clear();
                    self.clear_queue_pause();
                }
                self.older = None;
                self.prune_answer_tracking();
                self.md.clear();
                self.clear_tool_ui_state();
                self.last_wrapped_rows = None;
                self.last_viewport_rows = None;
                self.scroll_back = 0;
                None
            }
            "/pinned" => match args {
                "hide" | "off" | "clear" => {
                    self.pinned_visible = false;
                    Some(Action::Status(
                        "pinned component hidden; /pinned show restores it".into(),
                    ))
                }
                "show" | "on" => {
                    if self.pinned.is_some() {
                        self.pinned_visible = true;
                        Some(Action::Status("pinned component shown".into()))
                    } else {
                        Some(Action::Status("no pinned component to show".into()))
                    }
                }
                "" => {
                    self.pinned_visible = !self.pinned_visible;
                    let state = if self.pinned_visible {
                        "shown"
                    } else {
                        "hidden"
                    };
                    Some(Action::Status(format!("pinned component {state}")))
                }
                _ => Some(Action::Status("usage: /pinned [show|hide]".into())),
            },
            "/help" => {
                self.push_help();
                self.scroll_back = 0;
                None
            }
            "/new" => {
                if self.busy {
                    // Keep rows the daemon may still act through, but do not
                    // let old queued prompts start after settlement.
                    self.prepare_new_session();
                } else {
                    self.clear_for_new_session();
                }
                Some(Action::RequestNewSession { cwd: None })
            }
            "/rename" => {
                if args.is_empty() {
                    Some(Action::Status("usage: /rename <title>".into()))
                } else {
                    Some(Action::SetSessionTitle(args.to_string()))
                }
            }
            "/model" => {
                if args.is_empty() {
                    // Bare `/model` opens the picker — nobody memorizes ids.
                    Some(Action::OpenModels)
                } else {
                    Some(Action::SetModel(args.to_string()))
                }
            }
            "/thinking" => match Self::parse_thinking(args) {
                Ok(level) => Some(Action::SetThinking(level)),
                Err(usage) => Some(Action::Status(usage)),
            },
            "/models" => Some(Action::OpenModels),
            "/advisor" => Some(Action::OpenAdvisor),
            "/memory" => {
                if !args.is_empty() {
                    self.keep_in_history(name, args);
                }
                Some(Action::Memory(MemoryAction::Typed(args.to_owned())))
            }
            "/rewind" => Some(Action::Rewind(RewindAction::Open)),
            "/context" => Some(Action::Inspect(Topic::Context)),
            "/extensions" => Some(Action::Inspect(Topic::Extensions)),
            "/diff" => Some(Action::Inspect(Topic::Changes)),
            "/jobs" => Some(match args.split_whitespace().collect::<Vec<_>>()[..] {
                [] => Action::Inspect(Topic::Jobs),
                ["stop", number] => match number.parse() {
                    Ok(number) => Action::StopJobs(Some(number)),
                    Err(_) => Action::Status(format!("{number} is no number of a job")),
                },
                _ => Action::Status("usage: /jobs or /jobs stop <number>".into()),
            }),
            "/spend" => Some(Action::Inspect(Topic::Spend)),
            "/rules" => Some(Action::Inspect(Topic::Rules)),
            "/status" => Some(Action::Inspect(Topic::Status)),
            "/lsp" => Some(Action::Inspect(Topic::LanguageServers)),
            "/mcp" => Some(Action::Mcp(args.to_string())),
            "/image" => {
                let path = if args.trim().is_empty() {
                    self.latest_image()
                } else {
                    Some(args.trim().to_string())
                };
                match path {
                    Some(p) => Some(Action::ViewImage(p)),
                    None => Some(Action::Status(
                        "no image in this chat yet (agents show one with ![](path))".into(),
                    )),
                }
            }
            "/login" => {
                // Bare `/login` opens the provider popup (OAuth + API keys);
                // `/login claude|codex [label]` keeps the direct browser flow.
                if args.trim().is_empty() {
                    Some(Action::OpenProviders)
                } else if let Some(hint) = Self::cli_login_hint(args) {
                    Some(Action::Status(hint.to_string()))
                } else {
                    match Self::login_target(args) {
                        Ok(target) => Some(Action::Login(target)),
                        Err(usage) => Some(Action::Status(usage)),
                    }
                }
            }
            // `/cd [path]`: the app owns the workspace root, so hand it the raw
            // argument and let it resolve, validate, and re-root. Bare `/cd`
            // reports the current root rather than erroring.
            "/cd" => Some(Action::SwitchProject(args.trim().to_string())),
            "/providers" => Some(Action::OpenProviders),
            "/compact" => Some(Action::CompactSession),
            "/goal" => Some(Action::Goal(match args.to_ascii_lowercase().as_str() {
                "" => None,
                "done" => Some(SessionGoalUpdate::Complete),
                "clear" => Some(SessionGoalUpdate::Clear),
                _ => {
                    self.keep_in_history(name, args);
                    Some(SessionGoalUpdate::Set { text: args.into() })
                }
            })),
            "/handoff" => {
                if !args.is_empty() {
                    self.keep_in_history(name, args);
                }
                Some(Action::Handoff(args.into()))
            }
            "/copy" => match self.last_reply() {
                Some(text) => Some(Action::CopyToClipboard(text)),
                None => Some(Action::Status("nothing to copy yet".into())),
            },
            // Pane/center navigation — the app owns Focus/Center, so emit a
            // targeted Navigate and let it move there.
            "/sessions" => Some(Action::Navigate(Nav::Sessions)),
            "/resume" => Some(Action::OpenResume),
            // Surface handoff — the app owns the bound session id and the OS
            // open; it answers with an honest notice when nothing is bound yet.
            "/web" => Some(Action::OpenInSurface(SurfaceTarget::Web)),
            "/desk" => Some(Action::OpenInSurface(SurfaceTarget::Desktop)),
            // Cross-device handoff — the app resolves+copies the URL; the
            // BeamReady follow-up comes back here for the QR render.
            "/beam" => Some(Action::BeamSession),
            "/connect" => Some(Action::Connect(ConnectAction::Open)),
            "/devices" => Some(Action::Devices(DevicesAction::Open)),
            "/logout" => Some(Action::Logout(LogoutAction::Open)),
            "/files" => Some(Action::Navigate(Nav::Files)),
            "/flow" => Some(Action::Navigate(Nav::Flow)),
            "/graph" => Some(Action::Navigate(Nav::Graph)),
            "/board" => Some(Action::OpenBoard {
                room_key: if args.is_empty() {
                    None
                } else {
                    Some(args.to_string())
                },
            }),
            "/terminal" => Some(Action::Navigate(Nav::Terminal)),
            "/settings" => Some(Action::OpenSettings),
            "/permissions" => Some(Action::OpenPermissions),
            _ => Some(Action::Status(format!("unknown command: {name}"))),
        }
    }

    /// The daemon may refuse a command, so ↑ has to bring its text back.
    fn keep_in_history(&mut self, name: &str, args: &str) {
        self.history.push(&format!("{name} {args}"));
        self.reset_history_nav();
    }

    pub(crate) fn prepare_new_session(&mut self) {
        self.queued_prompts.clear();
        self.turns.retain(|turn| !matches!(turn, Turn::Queued(_)));
        self.clear_queue_pause();
    }

    /// Stamp the next mount sequence on an answerable component id.
    fn stamp_answer(&mut self, component_id: &str) -> u64 {
        self.answer_seq += 1;
        self.answer_mounts
            .insert(component_id.to_string(), self.answer_seq);
        self.answer_seq
    }

    fn forget_answer(&mut self, component_id: &str) {
        self.answer_mounts.remove(component_id);
        self.answer_in_flight.remove(component_id);
        self.confirm_focus.remove(component_id);
        self.choice_cursor.remove(component_id);
    }

    fn clear_answer_tracking(&mut self) {
        self.answer_mounts.clear();
        self.answer_in_flight.clear();
        self.confirm_focus.clear();
        self.choice_cursor.clear();
    }

    /// Drop answer tracking for ids no longer shown inline or pinned.
    fn prune_answer_tracking(&mut self) {
        let live: HashSet<String> = self
            .turns
            .iter()
            .chain(self.pinned.iter())
            .filter_map(|turn| match turn {
                Turn::Component { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect();
        self.answer_mounts.retain(|id, _| live.contains(id));
        self.answer_in_flight.retain(|id, _| live.contains(id));
        self.confirm_focus.retain(|id, _| live.contains(id));
        self.choice_cursor.retain(|id, _| live.contains(id));
    }

    /// The confirm that answer keys target and its focused button (`true`
    /// for `[Y]`), for highlighting.
    fn focused_confirm(&self) -> Option<(String, bool)> {
        let (id, _, _) = self.newest_pending(Some("confirm"))?;
        let focus = self.confirm_focus.get(id).copied().unwrap_or(true);
        Some((id.clone(), focus))
    }

    /// The newest unresolved card when it is a `choice`, with its stored or
    /// default cursor, for highlighting.
    fn focused_choice(&self) -> Option<(String, ChoiceCursor)> {
        let (id, kind, _) = self.newest_pending(None)?;
        if kind != "choice" {
            return None;
        }
        let cursor = self.choice_cursor.get(id).cloned().unwrap_or_default();
        Some((id.clone(), cursor))
    }

    /// `None` leaves the key to the composer. `Some(None)` consumes it.
    /// `Some(Some(action))` submits the newest pending `choice`.
    fn choice_key(&mut self, key: KeyEvent) -> Option<Option<Action>> {
        if self.dictation.replaces_composer() {
            return None;
        }
        let (component_id, props) = {
            let (id, kind, props) = self.newest_pending(None)?;
            if kind != "choice" {
                return None;
            }
            (id.clone(), props.clone())
        };
        if self.answer_in_flight.contains_key(&component_id) {
            return None;
        }
        let options = choice_options(&props);
        let multi = choice_flag(&props, "multi");
        let allow_other = choice_flag(&props, "allow_other");
        let rows = options.len() + usize::from(allow_other);
        if rows == 0 {
            return None;
        }
        let mut cursor = self
            .choice_cursor
            .get(&component_id)
            .cloned()
            .unwrap_or_default();
        let typing_other = allow_other && cursor.row == options.len();
        if !self.input.is_empty() && !typing_other {
            return None;
        }
        if typing_other && !self.input.is_empty() {
            let plain_enter = key.modifiers.is_empty() && key.code == KeyCode::Enter;
            if !plain_enter {
                return None;
            }
            let other = self.input.trim().to_string();
            if other.is_empty() {
                return None;
            }
            self.input.clear();
            self.cursor = None;
            let selected = if multi {
                choice_toggled_ids(&options, &cursor.toggled)
            } else {
                Vec::new()
            };
            return Some(Some(self.submit_answer(
                component_id,
                ComponentAnswer::Choice {
                    selected,
                    other: Some(other),
                },
            )));
        }

        let plain = key.modifiers.is_empty();
        let plain_or_shift = plain || key.modifiers == KeyModifiers::SHIFT;
        let last = rows - 1;
        match key.code {
            KeyCode::Up if plain => {
                cursor.row = cursor.row.min(last).saturating_sub(1);
                self.choice_cursor.insert(component_id, cursor);
                Some(None)
            }
            KeyCode::Down if plain => {
                cursor.row = cursor.row.min(last).saturating_add(1).min(last);
                self.choice_cursor.insert(component_id, cursor);
                Some(None)
            }
            KeyCode::Char('o') if plain && !typing_other && allow_other => {
                cursor.row = options.len();
                self.choice_cursor.insert(component_id, cursor);
                Some(None)
            }
            KeyCode::Char(digit @ '1'..='9') if plain_or_shift && !typing_other => {
                let index = (digit as u8 - b'1') as usize;
                if index >= options.len() {
                    return None;
                }
                cursor.row = index;
                if !multi {
                    let id = options[index].0.clone();
                    self.choice_cursor.insert(component_id.clone(), cursor);
                    return Some(Some(self.submit_answer(
                        component_id,
                        ComponentAnswer::Choice {
                            selected: vec![id],
                            other: None,
                        },
                    )));
                }
                if !cursor.toggled.remove(&index) {
                    cursor.toggled.insert(index);
                }
                self.choice_cursor.insert(component_id, cursor);
                Some(None)
            }
            KeyCode::Char(' ') if plain_or_shift && multi && !typing_other => {
                if cursor.row >= options.len() {
                    return None;
                }
                let index = cursor.row;
                if !cursor.toggled.remove(&index) {
                    cursor.toggled.insert(index);
                }
                self.choice_cursor.insert(component_id, cursor);
                Some(None)
            }
            KeyCode::Enter if plain => {
                let selected = choice_toggled_ids(&options, &cursor.toggled);
                if !selected.is_empty() {
                    return Some(Some(self.submit_answer(
                        component_id,
                        ComponentAnswer::Choice {
                            selected,
                            other: None,
                        },
                    )));
                }
                if !typing_other {
                    if let Some((id, _, _)) = options.get(cursor.row) {
                        return Some(Some(self.submit_answer(
                            component_id,
                            ComponentAnswer::Choice {
                                selected: vec![id.clone()],
                                other: None,
                            },
                        )));
                    }
                    return None;
                }
                Some(None)
            }
            _ => None,
        }
    }

    /// Mark an answer in flight for its current mount and ask App to post it.
    /// The card settles only on `ComponentAnswerResult` `Ok`.
    fn submit_answer(&mut self, component_id: String, answer: ComponentAnswer) -> Action {
        let seq = match self.answer_mounts.get(&component_id) {
            Some(seq) => *seq,
            None => self.stamp_answer(&component_id),
        };
        self.answer_in_flight.insert(component_id.clone(), seq);
        Action::ComponentAnswer {
            component_id,
            answer,
        }
    }

    /// The newest unresolved answerable component (restricted to kind `only`
    /// when given) across the transcript and the pinned slot: highest mount
    /// sequence first; an unstamped card falls back to its transcript index,
    /// with the pinned slot after every turn. Returns `(id, kind, props)`.
    fn newest_pending(&self, only: Option<&str>) -> Option<(&String, &String, &serde_json::Value)> {
        let pinned_pos = self.turns.len();
        self.turns
            .iter()
            .enumerate()
            .chain(self.pinned.iter().map(|turn| (pinned_pos, turn)))
            .filter_map(|(pos, turn)| match turn {
                Turn::Component {
                    id,
                    kind,
                    props,
                    resolved: None,
                } if ANSWERABLE_KINDS.contains(&kind.as_str())
                    && only.is_none_or(|only| only == kind) =>
                {
                    Some((
                        (self.answer_mounts.get(id).copied(), pos),
                        (id, kind, props),
                    ))
                }
                _ => None,
            })
            .max_by_key(|(key, _)| *key)
            .map(|(_, found)| found)
    }

    /// Settle the newest unresolved component of the answer's kind with this
    /// id, pinned first.
    fn settle_answer(&mut self, component_id: &str, answer: &ComponentAnswer) -> bool {
        for turn in self.pinned.iter_mut().chain(self.turns.iter_mut().rev()) {
            if let Turn::Component {
                id, kind, resolved, ..
            } = turn
            {
                if id == component_id && kind == answer.kind() && resolved.is_none() {
                    *resolved = Some(answer.clone());
                    return true;
                }
            }
        }
        false
    }

    fn clear_for_new_session(&mut self) {
        self.reset_session_usage();
        self.reset_session_steer_state();
        self.turns.clear();
        self.older = None;
        self.md.clear();
        self.clear_tool_ui_state();
        self.pinned = None;
        self.pinned_visible = true;
        self.clear_answer_tracking();
        self.queued_prompts.clear();
        self.clear_queue_pause();
        self.last_wrapped_rows = None;
        self.last_viewport_rows = None;
        self.scroll_back = 0;
        self.busy = false;
        self.pending_submission_id = None;
        self.accepted_submission_id = None;
        self.accepted_turn_id = None;
        self.observed_turn_id = None;
        self.finished_while_awaiting_ack.clear();
    }

    /// The text of the newest assistant reply, for `/copy`.
    #[cfg(test)]
    pub(crate) fn last_reply_for_test(&self) -> Option<String> {
        self.last_reply()
    }

    #[cfg(test)]
    pub(crate) fn steer_pending_flags_for_test(&self) -> Vec<(String, bool)> {
        self.turns
            .iter()
            .filter_map(|turn| match turn {
                Turn::Steer {
                    steer_id, pending, ..
                } => Some((steer_id.clone(), *pending)),
                _ => None,
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn steer_row_texts_for_test(&self) -> Vec<(String, String)> {
        self.turns
            .iter()
            .filter_map(|turn| match turn {
                Turn::Steer { steer_id, text, .. } => Some((steer_id.clone(), text.clone())),
                _ => None,
            })
            .collect()
    }

    fn last_reply(&self) -> Option<String> {
        // The newest assistant block, plus an older block when one of Ocean's
        // own notices is what split it off: a notice pushed while a reply
        // streams cuts that reply in two, and `/copy` wants all of it. Blocks
        // that are merely adjacent are separate messages (a resumed transcript
        // lists each round's text as its own block) and are never merged.
        let mut parts: Vec<&str> = Vec::new();
        let mut crossed_notice = false;
        for turn in self.turns.iter().rev() {
            match turn {
                Turn::Assistant(text) if parts.is_empty() => {
                    if !text.trim().is_empty() {
                        parts.push(text);
                    }
                }
                Turn::Assistant(text) if crossed_notice => {
                    parts.push(text);
                    crossed_notice = false;
                }
                Turn::Notice(_) => crossed_notice = !parts.is_empty(),
                _ if parts.is_empty() => {}
                _ => break,
            }
        }
        parts.reverse();
        let reply = parts.concat();
        (!reply.trim().is_empty()).then_some(reply)
    }

    /// Push `/help` output into the transcript as an assistant block — the
    /// markdown-lite renderer styles the headings, bullets, and inline `code`.
    /// Sections follow the registry's breadcrumb groups. Commands only: no
    /// shortcut list is printed anywhere, per the no-instructions house rule.
    fn push_help(&mut self) {
        let mut body = String::from("# commands\n");
        let mut last_group = "";
        for c in slash::COMMANDS {
            if c.group != last_group {
                body.push_str(&format!("\n## {}\n", c.group));
                last_group = c.group;
            }
            body.push_str(&format!("- `{}` — {}\n", c.name, c.desc));
        }
        self.turns.push(Turn::Notice(body));
    }

    /// Show the session goal in the transcript, where a long one stays readable.
    pub(crate) fn push_goal(&mut self, goal: &SessionGoal) {
        let state = match goal.status {
            SessionGoalStatus::Active => "active",
            SessionGoalStatus::Done => "done",
        };
        let text: Vec<String> = goal.text.lines().map(sanitize_line).collect();
        self.turns.push(Turn::Notice(format!(
            "# session goal · {state}\n\n{}",
            text.join("\n")
        )));
        self.scroll_back = 0;
    }

    /// Say where `/handoff` wrote to, where the path can be opened and copied.
    pub(crate) fn push_handoff(&mut self, path: &str) {
        self.turns.push(Turn::Notice(format!(
            "# handover written\n\n[open it]({})\n\nIn a new chat, `/handoff` continues from it.",
            sanitize_line(path)
        )));
        self.scroll_back = 0;
    }

    /// Push the `/beam` handoff into the transcript: a scannable QR (inside a
    /// code fence so the markdown reflow can't mangle it) plus the URL in
    /// line, which the app has already copied to the clipboard. The QR is
    /// INVERTED for the dark chat bed — scanners want dark modules on a
    /// light field, and here the filled half-blocks read as the light field.
    /// A pane narrower than the code corrupts the scan, so the URL always
    /// rides along as the copyable fallback.
    fn push_beam(&mut self, url: &str) {
        let mut body = String::from(
            "# beam this chat\n\nScan to open it on your other device (first visit there asks for the surface login):\n\n```\n",
        );
        match Self::qr_lines(url) {
            Some(rows) => {
                for row in rows {
                    body.push_str(&row);
                    body.push('\n');
                }
            }
            None => body.push_str("(link too long for a QR — use the URL below)\n"),
        }
        body.push_str("```\n\n`");
        body.push_str(url);
        body.push_str("` — copied to your clipboard\n");
        self.turns.push(Turn::Notice(body));
        self.scroll_back = 0;
    }

    /// Render `content` as QR rows of Unicode half-blocks (two module rows
    /// per terminal row, quiet zone on) with the module/field polarity
    /// swapped for dark backgrounds. `None` when the content can't be encoded
    /// (too long for a single code at EC level M).
    fn qr_lines(content: &str) -> Option<Vec<String>> {
        let code = qrcode::QrCode::with_error_correction_level(content, qrcode::EcLevel::M).ok()?;
        let raw = code
            .render::<qrcode::render::unicode::Dense1x2>()
            .quiet_zone(true)
            .build();
        Some(
            raw.lines()
                .map(|line| {
                    line.chars()
                        .map(|c| match c {
                            ' ' => '█',
                            '█' => ' ',
                            '▀' => '▄',
                            '▄' => '▀',
                            other => other,
                        })
                        .collect()
                })
                .collect(),
        )
    }

    /// Render the floating command palette just above the composer. On the bare
    /// `/` the registry renders as breadcrumbed group SECTIONS with muted
    /// headers, like the file tree's grouping; while filtering, rows are flat
    /// ranked matches carrying a muted `group ›` breadcrumb so you still see
    /// where a command lives. The selection rides on a `BG_HL` bed. Overlaid
    /// last so it sits on top of the transcript.
    fn draw_menu(&self, frame: &mut Frame, composer: Rect, matches: &[PaletteCommand]) {
        if matches.is_empty() {
            return;
        }
        // Grouped mode on the bare `/` (matches are in registry order there).
        let grouped = self.input == "/";

        // Build the visible row list: command rows indexed into `matches`, plus
        // (in grouped mode) a header row at each group boundary.
        enum Row<'a> {
            Header(&'static str),
            Cmd(usize, &'a PaletteCommand),
        }
        let mut rows: Vec<Row> = Vec::new();
        let mut last_group = "";
        for (i, c) in matches.iter().enumerate() {
            if grouped && c.group != last_group {
                rows.push(Row::Header(c.group));
                last_group = c.group;
            }
            rows.push(Row::Cmd(i, c));
        }

        let cap = (composer.y as usize).saturating_sub(3).clamp(1, 26);
        let shown = rows.len().min(cap);
        let sel = self.menu_sel.min(matches.len() - 1);

        // Width fits the widest ACTUAL row, capped to the composer width. A
        // command row renders as ` {marker} ` (3) + breadcrumb (filtered mode)
        // + `{:<11}` name + ` — ` (3) + desc; mirror that exactly or long
        // descriptions clip mid-word.
        let crumb_w = |c: &PaletteCommand| {
            if grouped {
                0
            } else {
                c.group.chars().count() + 3 // "group › "
            }
        };
        let content_w = rows
            .iter()
            .take(shown)
            .map(|r| match r {
                Row::Header(gname) => 2 + gname.chars().count(),
                Row::Cmd(_, c) => {
                    3 + crumb_w(c) + c.name.chars().count().max(11) + 3 + c.desc.chars().count()
                }
            })
            .max()
            .unwrap_or(24);
        let width = ((content_w as u16) + 2/* borders */)
            .min(composer.width)
            .max(24);
        let height = shown as u16 + 2; // top+bottom border
        let y = composer.y.saturating_sub(height);
        let area = Rect::new(composer.x, y, width, height);

        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::EDGE).bg(theme::SLATE))
            .style(Style::default().bg(theme::SLATE))
            .title(Span::styled(
                " commands ",
                Style::default()
                    .fg(theme::BLUE)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        // Scroll the row window to keep the SELECTED row visible — with the
        // registry grown past the overlay cap, the cursor used to walk off the
        // bottom (or the top groups were simply unreachable) while the window
        // stayed pinned to the first rows.
        let sel_row = rows
            .iter()
            .position(|r| matches!(r, Row::Cmd(i, _) if *i == sel))
            .unwrap_or(0);
        let scroll = sel_row
            .saturating_sub(shown.saturating_sub(1))
            .min(rows.len().saturating_sub(shown));

        for (row_i, row) in rows.iter().enumerate().skip(scroll).take(shown) {
            let row_y = (row_i - scroll) as u16;
            match row {
                Row::Header(gname) => {
                    // Muted section header, file-tree style: `▾ group`.
                    frame.render_widget(
                        Paragraph::new(Line::from(vec![
                            Span::styled(
                                format!(" {} ", g("▾", "v")),
                                Style::default().fg(theme::DEEPBLUE),
                            ),
                            Span::styled(
                                gname.to_string(),
                                Style::default()
                                    .fg(theme::BLUE)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ]))
                        .style(Style::default().bg(theme::SLATE)),
                        Rect::new(inner.x, inner.y + row_y, inner.width, 1),
                    );
                }
                Row::Cmd(i, c) => {
                    let selected = *i == sel;
                    let bed = if selected { theme::BG_HL } else { theme::SLATE };
                    let name_fg = if selected { theme::CYAN } else { theme::FG };
                    let marker = if selected { g("❯", ">") } else { " " };
                    let mut spans = vec![Span::styled(
                        format!(" {marker} "),
                        Style::default().fg(theme::CYAN),
                    )];
                    if !grouped {
                        // Filtered rows carry their breadcrumb: `group › /name`.
                        spans.push(Span::styled(
                            format!("{} {} ", c.group, g("›", ">")),
                            Style::default().fg(theme::DEEPBLUE),
                        ));
                    }
                    spans.push(Span::styled(
                        format!("{:<11}", c.name),
                        Style::default().fg(name_fg).add_modifier(Modifier::BOLD),
                    ));
                    spans.push(Span::styled(
                        format!(" {} {}", g("—", "-"), c.desc),
                        Style::default().fg(theme::COMMENT),
                    ));
                    frame.render_widget(
                        Paragraph::new(Line::from(spans)).style(Style::default().bg(bed)),
                        Rect::new(inner.x, inner.y + row_y, inner.width, 1),
                    );
                }
            }
        }
        // No footer legend: overlays carry no printed instructions, and the
        // selection window already scrolls to keep the cursor visible.
    }

    /// Render the `@` file-mention picker just above the composer: ranked file
    /// paths with the basename emphasized, selection on a `BG_HL` bed. Same
    /// floating idiom as the `/` palette.
    fn draw_mentions(&self, frame: &mut Frame, composer: Rect, matches: &[String]) {
        if matches.is_empty() {
            return;
        }
        let cap = (composer.y as usize).saturating_sub(3).clamp(1, 8);
        let shown = matches.len().min(cap);
        let sel = self.mention_sel.min(shown - 1);

        let content_w = matches
            .iter()
            .take(shown)
            .map(|p| 3 + 1 + p.chars().count()) // " ❯ " + "@" + path
            .max()
            .unwrap_or(24);
        let width = ((content_w as u16) + 2).min(composer.width).max(24);
        let height = shown as u16 + 2;
        let y = composer.y.saturating_sub(height);
        let area = Rect::new(composer.x, y, width, height);

        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::EDGE).bg(theme::SLATE))
            .style(Style::default().bg(theme::SLATE))
            .title(Span::styled(
                " files ",
                Style::default()
                    .fg(theme::BLUE)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        for (i, p) in matches.iter().take(shown).enumerate() {
            let selected = i == sel;
            let bed = if selected { theme::BG_HL } else { theme::SLATE };
            let marker = if selected { g("❯", ">") } else { " " };
            // dir prefix muted, basename bright — you pick by basename.
            let (dir, base) = match p.rsplit_once('/') {
                Some((d, b)) => (format!("{d}/"), b.to_string()),
                None => (String::new(), p.clone()),
            };
            let spans = vec![
                Span::styled(format!(" {marker} "), Style::default().fg(theme::CYAN)),
                Span::styled("@", Style::default().fg(theme::CYAN)),
                Span::styled(dir, Style::default().fg(theme::COMMENT)),
                Span::styled(
                    base,
                    Style::default()
                        .fg(if selected { theme::CYAN } else { theme::FG })
                        .add_modifier(Modifier::BOLD),
                ),
            ];
            frame.render_widget(
                Paragraph::new(Line::from(spans)).style(Style::default().bg(bed)),
                Rect::new(inner.x, inner.y + i as u16, inner.width, 1),
            );
        }
    }

    /// Render the ⌃R history-search overlay above the composer: a title row
    /// carrying the live query, then fuzzy-matched history entries (newest
    /// first) with the selection on a `BG_HL` bed. Same popup skin as the `/`
    /// palette.
    fn draw_search(&self, frame: &mut Frame, composer: Rect) {
        let matches = self.search_matches();
        let query = self.search.as_ref().map(|s| s.query.as_str()).unwrap_or("");
        let sel = self.search.as_ref().map(|s| s.sel).unwrap_or(0);
        let shown = matches.len().min(8);
        let sel = sel.min(shown.saturating_sub(1));

        // Width fits the widest entry (capped), with a sane floor.
        let content_w = matches
            .iter()
            .take(shown)
            .filter_map(|&i| self.history.get(i))
            .map(|e| e.chars().take(60).count())
            .max()
            .unwrap_or(24)
            .max(query.chars().count() + 4);
        let width = ((content_w as u16) + 6).min(composer.width).max(24);
        let height = shown.max(1) as u16 + 2; // top+bottom border
        let y = composer.y.saturating_sub(height);
        let area = Rect::new(composer.x, y, width, height);

        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::EDGE).bg(theme::SLATE))
            .style(Style::default().bg(theme::SLATE))
            .title(Span::styled(
                format!(" {} history: {query}", g("⌕", "?")),
                Style::default()
                    .fg(theme::BLUE)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        if matches.is_empty() {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    " no matching history",
                    Style::default().fg(theme::COMMENT),
                ))
                .style(Style::default().bg(theme::SLATE)),
                Rect::new(inner.x, inner.y, inner.width, 1),
            );
        }
        for (i, &hidx) in matches.iter().take(shown).enumerate() {
            let selected = i == sel;
            let bed = if selected { theme::BG_HL } else { theme::SLATE };
            let fg = if selected { theme::CYAN } else { theme::FG };
            let marker = if selected { g("❯", ">") } else { " " };
            // Flatten newlines (multi-line prompts) into the one-row preview.
            let preview = self
                .history
                .get(hidx)
                .map(|e| one_line(e, inner.width.saturating_sub(4) as usize))
                .unwrap_or_default();
            let row = Line::from(vec![
                Span::styled(format!(" {marker} "), Style::default().fg(theme::CYAN)),
                Span::styled(preview, Style::default().fg(fg)),
            ]);
            frame.render_widget(
                Paragraph::new(row).style(Style::default().bg(bed)),
                Rect::new(inner.x, inner.y + i as u16, inner.width, 1),
            );
        }
    }

    /// Submit the composer the way Enter does: slash commands, steering a busy
    /// turn, queueing for Alt+Enter or Tab, or starting a turn when idle.
    fn submit_composer(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Option<Action> {
        let text = self.input.trim().to_string();
        if text.is_empty() {
            return if self.busy {
                None
            } else {
                self.release_terminal_queued_prompt()
            };
        }
        // A markdown backtick accidentally prefixed the real incident's
        // stop command. Stop/abort are control-only and safe to recover;
        // never send that typo to the model as another queued prompt.
        if matches!(text.as_str(), "`/stop" | "`/stop`" | "`/abort" | "`/abort`") {
            let command = if text.contains("abort") {
                "/abort"
            } else {
                "/stop"
            };
            return self.run_slash(command, "");
        }
        if text.starts_with('/') {
            let text = self.input.trim_start().to_owned();
            let (name, args) = match text.split_once(char::is_whitespace) {
                Some((n, a)) => (n, a),
                None => (text.as_str(), ""),
            };
            // `/Model x` is the command, not a prompt for the model.
            let command = name.to_ascii_lowercase();
            if slash::is_command(&command)
                || self
                    .project_commands
                    .commands
                    .iter()
                    .any(|c| c.name == command)
            {
                return self.run_slash(&command, args);
            }
            let looks_like_cmd = name
                .strip_prefix('/')
                .map(|n| {
                    !n.is_empty()
                        && n.chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                })
                .unwrap_or(false);
            if looks_like_cmd {
                let hint = if let Some(nearest) = slash::nearest(name) {
                    format!(
                        "unknown command {name} — did you mean {nearest}?  /help lists commands"
                    )
                } else {
                    format!("unknown command {name} — /help lists commands")
                };
                self.turns.push(Turn::Notice(hint.clone()));
                return Some(Action::Status(hint));
            }
        }
        if self.busy || self.queued_prompts_paused {
            self.history.push(&text);
            self.reset_history_nav();
            self.input.clear();
            self.cursor = None;
            self.scroll_back = 0;
            if self.busy && busy_enter_route(code, modifiers) == BusyEnterRoute::Steer {
                return Some(Action::Steer { text });
            }
            self.turns.push(Turn::Queued(text.clone()));
            self.queued_prompts.push_back(text);
            return Some(Action::Status(format!(
                "message queued · {} waiting",
                self.queued_prompts.len()
            )));
        }
        self.history.push(&text);
        self.reset_history_nav();
        self.input.clear();
        self.cursor = None;
        self.scroll_back = 0;
        self.turns.push(Turn::User(text.clone()));
        self.busy = true;
        self.clear_queue_pause();
        self.next_submission_id = self.next_submission_id.wrapping_add(1);
        let submission_id = self.next_submission_id;
        self.pending_submission_id = Some(submission_id);
        self.observed_turn_id = None;
        Some(Action::SubmitPrompt {
            submission_id,
            prompt: text,
        })
    }
}

impl Component for ChatComponent {
    /// Bracketed paste into the chat surface. While the ⌃R search overlay is
    /// open the paste feeds its single-line query; otherwise it inserts into
    /// the composer verbatim (newlines included) and NEVER submits.
    fn handle_paste(&mut self, text: &str) -> Option<Action> {
        if let Some(s) = self.search.as_mut() {
            s.query.extend(text.chars().filter(|c| !c.is_control()));
            s.sel = 0;
            return None;
        }
        if let Some(denial) = self.denial.as_mut() {
            denial.paste(text);
            return None;
        }
        let clean = paste_text(text);
        if clean.is_empty() {
            return None;
        }
        self.insert_at_cursor(&clean);
        self.reset_history_nav();
        self.menu_sel = 0;
        self.mention_sel = 0;
        None
    }

    fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        // The ⌃R history-search overlay is modal: while open, all keys drive it.
        if self.search.is_some() {
            return self.handle_search_key(key);
        }
        self.drop_idle_denial();
        if self.denial.is_some() {
            return self.denial_key(key);
        }
        // Confirm answers: unmodified (or Shift) Y/N on the newest unresolved
        // confirm, inline or pinned, ask App to post the choice. The card
        // settles only when `ComponentConfirmResult` reports the daemon
        // accepted it; a repeat answer while the POST is in flight is dropped.
        if let Some(confirmed) = match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => Some(true),
            KeyCode::Char('n') | KeyCode::Char('N') => Some(false),
            _ => None,
        } {
            // Ctrl-Y/Ctrl-N stay on the permission and yank path; Alt is not
            // a confirm answer.
            if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT {
                if let Some((component_id, _, _)) = self.newest_pending(Some("confirm")) {
                    let component_id = component_id.clone();
                    if self.answer_in_flight.contains_key(&component_id) {
                        return None;
                    }
                    return Some(
                        self.submit_answer(component_id, ComponentAnswer::Confirm(confirmed)),
                    );
                }
            }
        }
        if let Some(action) = self.choice_key(key) {
            return action;
        }
        // Confirm buttons: with an idle, empty composer, unmodified ←/→ move
        // focus between [Y] and [N] on the newest unresolved confirm and Enter
        // submits the focused choice through the same in-flight path. Once
        // the card is answered or while its POST is in flight these keys keep
        // their normal meaning.
        if key.modifiers.is_empty()
            && matches!(key.code, KeyCode::Left | KeyCode::Right | KeyCode::Enter)
            && self.input.is_empty()
            && !self.dictation.replaces_composer()
        {
            if let Some((component_id, focus)) = self.focused_confirm() {
                if !self.answer_in_flight.contains_key(&component_id) {
                    if key.code == KeyCode::Enter {
                        return Some(
                            self.submit_answer(component_id, ComponentAnswer::Confirm(focus)),
                        );
                    }
                    self.confirm_focus.insert(component_id, !focus);
                    return None;
                }
            }
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            // Permission decisions work even mid-stream, and come before what the
            // keys mean otherwise.
            let choice = match key.code {
                KeyCode::Char('y') => Some(Choice::Allow),
                KeyCode::Char('r') => Some(Choice::AllowAll),
                KeyCode::Char('n') => Some(Choice::Deny),
                _ => None,
            };
            let waiting = self.waiting_permissions();
            if let Some(choice) = choice.filter(|_| !waiting.is_empty()) {
                return self.press_approval(&waiting, choice);
            }
            match key.code {
                KeyCode::Char('n') => return None,
                KeyCode::Char('y') => {
                    self.yank();
                    return None;
                }
                // ⌃J: newline in the composer at the cursor.
                KeyCode::Char('j') => {
                    self.insert_at_cursor("\n");
                    return None;
                }
                // ⌃O: toggle tool-card expansion.
                KeyCode::Char('o') => {
                    self.tools_expanded = !self.tools_expanded;
                    return None;
                }
                // ⌃R: open the fuzzy prompt-history search overlay.
                KeyCode::Char('r') => {
                    self.search = Some(HistorySearch::default());
                    return None;
                }
                // ⌃U: kill from line start to cursor.
                KeyCode::Char('u') => {
                    self.kill_to_start();
                    return None;
                }
                // ⌃K: kill from cursor to line end.
                KeyCode::Char('k') => {
                    self.kill_to_end();
                    return None;
                }
                // ⌃W: kill word before cursor.
                KeyCode::Char('w') => {
                    self.kill_word_backward();
                    return None;
                }
                // ⌃B / ⌃F: cursor left / right.
                KeyCode::Char('b') => {
                    self.cursor_left();
                    return None;
                }
                KeyCode::Char('f') => {
                    self.cursor_right();
                    return None;
                }
                // ⌃A / ⌃E: line start / line end.
                KeyCode::Char('a') => {
                    self.cursor_line_start();
                    return None;
                }
                KeyCode::Char('e') => {
                    self.cursor_line_end();
                    return None;
                }
                // ⌃D: delete the char at cursor (or end-of-input no-op).
                KeyCode::Char('d') => {
                    let c = self.cursor_byte();
                    if c < self.input.len() {
                        let ch = self.input[c..].chars().next().unwrap();
                        let end = c + ch.len_utf8();
                        self.input.drain(c..end);
                        if self.cursor.is_some_and(|cur| cur >= self.input.len()) {
                            self.cursor = None;
                        }
                        self.reset_history_nav();
                        self.menu_sel = 0;
                        self.mention_sel = 0;
                    }
                    return None;
                }
                // ⌃L: clear transcript when idle, no-op while busy. Preserves
                //      composer text and cursor position.
                KeyCode::Char('l') => {
                    if !self.busy {
                        self.turns.clear();
                        self.older = None;
                        self.md.clear();
                        self.clear_tool_ui_state();
                        self.queued_prompts.clear();
                        self.clear_queue_pause();
                        self.last_wrapped_rows = None;
                        self.last_viewport_rows = None;
                        self.scroll_back = 0;
                    }
                    return None;
                }
                _ => {}
            }
        }
        // ── Alt drawer navigation: traverse tool drawers in transcript order ─
        // Alt-↓/↑ move focus across tool drawers (wrapping end-to-end); Alt-Space
        // or Alt-Enter flips the focused drawer's open state. These NEVER touch
        // the composer: plain ↓/↑ recall history and plain Space/Enter edit/send,
        // so the disclosure controls stay out of the typing path.
        if key.modifiers.contains(KeyModifiers::ALT) {
            match key.code {
                KeyCode::Down => {
                    self.drawer_focus_next();
                    return None;
                }
                KeyCode::Up => {
                    self.drawer_focus_prev();
                    return None;
                }
                KeyCode::Char(' ') => {
                    self.toggle_focused_drawer();
                    return None;
                }
                KeyCode::Enter
                    if !(self.busy || self.queued_prompts_paused)
                        || self.input.trim().is_empty() =>
                {
                    self.toggle_focused_drawer();
                    return None;
                }
                _ => {}
            }
        }
        // ── `/` command palette: nav + execute intercept ─────────────────────
        // Active only while the composer is in command mode (input starts with
        // `/`). These keys drive the menu instead of the composer. NOTE: Tab is
        // swallowed by the app for focus-cycling before it reaches us, so Enter
        // is the primary execute key; Tab-to-complete is handled defensively in
        // case that routing ever changes.
        let matches = self.slash_matches();
        if !matches.is_empty() {
            match key.code {
                KeyCode::Up => {
                    self.menu_sel = self.menu_sel.saturating_sub(1);
                    return None;
                }
                KeyCode::Down => {
                    self.menu_sel = (self.menu_sel + 1).min(matches.len() - 1);
                    return None;
                }
                KeyCode::Tab => {
                    let sel = self.menu_sel.min(matches.len() - 1);
                    self.input = matches[sel].name.to_string();
                    self.menu_sel = 0;
                    self.cursor = None;
                    return None;
                }
                KeyCode::Enter => {
                    let sel = self.menu_sel.min(matches.len() - 1);
                    let name = matches[sel].name.clone();
                    return self.run_slash(&name, "");
                }
                KeyCode::Esc => {
                    self.input.clear();
                    self.menu_sel = 0;
                    self.cursor = None;
                    return None;
                }
                _ => {}
            }
        }
        // ── `@` file-mention picker: nav + insert intercept ──────────────────
        // Active while the trailing token starts with `@` and files match. Enter
        // / Tab insert the selected path into the composer (send stays a second
        // Enter); Esc drops the `@` sigil, closing the picker but keeping the
        // typed text.
        let mentions = self.mention_matches();
        if !mentions.is_empty() {
            match key.code {
                KeyCode::Up => {
                    self.mention_sel = self.mention_sel.saturating_sub(1);
                    return None;
                }
                KeyCode::Down => {
                    self.mention_sel = (self.mention_sel + 1).min(mentions.len() - 1);
                    return None;
                }
                KeyCode::Tab | KeyCode::Enter => {
                    let sel = self.mention_sel.min(mentions.len() - 1);
                    let path = mentions[sel].clone();
                    self.insert_mention(&path);
                    return None;
                }
                KeyCode::Esc => {
                    if let Some((at, _, _)) = self.mention_query() {
                        self.input.remove(at); // drop the `@`, keep the text
                                               // Shift cursor left if it was past the removed sigil.
                        if let Some(c) = self.cursor {
                            if c > at {
                                self.cursor = Some(c - 1);
                            }
                        }
                    }
                    self.mention_sel = 0;
                    return None;
                }
                _ => {}
            }
        }
        match (key.code, key.modifiers) {
            // Interrupt-and-send: Ctrl+Enter, with Esc as the fallback for
            // terminals that cannot send Ctrl+Enter.
            (KeyCode::Enter, m)
                if self.busy
                    && m.contains(KeyModifiers::CONTROL)
                    && !self.input.trim().is_empty() =>
            {
                Some(self.take_interrupt_and_send())
            }
            (KeyCode::Esc, _) if self.busy && !self.input.trim().is_empty() => {
                Some(self.take_interrupt_and_send())
            }
            (KeyCode::Esc, _) if self.busy => Some(Action::InterruptTurn),
            (KeyCode::Esc, _) if self.input.trim().is_empty() => self.cancel_wait(),
            (KeyCode::Enter, m) if self.busy && m.contains(KeyModifiers::CONTROL) => None,
            (KeyCode::PageUp, _) => self.reach_back(10),
            (KeyCode::PageDown, _) => {
                self.scroll_back = self.scroll_back.saturating_sub(10);
                None
            }
            // ↑/↓ recall history when the composer is empty or already
            // navigating; otherwise they no-op (scrolling is wheel/PgUp).
            (KeyCode::Up, KeyModifiers::NONE) => {
                self.history_prev();
                None
            }
            (KeyCode::Down, KeyModifiers::NONE) => {
                self.history_next();
                None
            }
            // Left / Right: cursor movement.
            (KeyCode::Left, _) => {
                self.cursor_left();
                self.history_idx = None;
                self.menu_sel = 0;
                self.mention_sel = 0;
                None
            }
            (KeyCode::Right, _) => {
                self.cursor_right();
                self.history_idx = None;
                self.menu_sel = 0;
                self.mention_sel = 0;
                None
            }
            // Home / End: line boundaries.
            (KeyCode::Home, _) => {
                self.cursor_line_start();
                None
            }
            (KeyCode::End, _) => {
                self.cursor_line_end();
                None
            }
            (code @ KeyCode::Enter, modifiers) | (code @ KeyCode::Tab, modifiers)
                if code == KeyCode::Enter
                    || ((self.busy || self.queued_prompts_paused)
                        && !self.input.trim().is_empty()) =>
            {
                self.submit_composer(code, modifiers)
            }
            (KeyCode::Backspace, _) => {
                let c = self.cursor_byte();
                if c > 0 {
                    let ch = self.input[..c].chars().next_back().unwrap();
                    let start = c - ch.len_utf8();
                    self.input.drain(start..c);
                    self.cursor = (start < self.input.len()).then_some(start);
                }
                self.history_idx = None;
                self.menu_sel = 0;
                self.mention_sel = 0;
                None
            }
            (KeyCode::Delete, _) => {
                let c = self.cursor_byte();
                if c < self.input.len() {
                    let ch = self.input[c..].chars().next().unwrap();
                    let end = c + ch.len_utf8();
                    self.input.drain(c..end);
                    if self.cursor.is_some_and(|cur| cur >= self.input.len()) {
                        self.cursor = None;
                    }
                }
                self.history_idx = None;
                self.menu_sel = 0;
                self.mention_sel = 0;
                None
            }
            (KeyCode::Char(c), m) if m == KeyModifiers::NONE || m == KeyModifiers::SHIFT => {
                self.insert_at_cursor(c.encode_utf8(&mut [0u8; 4]));
                self.history_idx = None;
                self.menu_sel = 0;
                self.mention_sel = 0;
                None
            }
            _ => None,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) -> Option<Action> {
        match mouse.kind {
            MouseEventKind::ScrollUp => return self.reach_back(3),
            MouseEventKind::ScrollDown => self.scroll_back = self.scroll_back.saturating_sub(3),
            // Left click on a rendered drawer header focuses and toggles that
            // one call. `drawer_hits` is rebuilt every draw from the exact
            // wrapped + scroll-adjusted geometry, so the hit routes to the
            // header actually painted under the cursor — correct even after a
            // preceding turn wraps, after scrolling, or after a resize. Wheel
            // scrolling is untouched. The toggle commits on a CLEAN click
            // only: the hit is armed on Down
            // and committed on Up, and any Drag in between disarms it (the
            // app-level drag-to-select-text gesture starts on the same Down,
            // so a selection sweep across a header must not toggle it). While
            // a composer overlay (⌃R search, `/` palette, `@` mentions) is up,
            // drawer hit-handling is skipped entirely: overlay rows paint OVER
            // transcript rows, and a click there must not fall through to the
            // hidden header underneath.
            MouseEventKind::Down(MouseButton::Left) => {
                self.pending_drawer_click = None;
                self.pending_link_click = None;
                if !self.overlay_active() {
                    self.pending_drawer_click = self
                        .drawer_hits
                        .iter()
                        .find(|h| {
                            h.row == mouse.row
                                && mouse.column >= h.col_start
                                && mouse.column < h.col_end
                        })
                        .map(|h| h.target.clone());
                    if self.pending_drawer_click.is_none() {
                        self.pending_link_click = self
                            .link_hits
                            .iter()
                            .find(|h| {
                                h.row == mouse.row
                                    && mouse.column >= h.col_start
                                    && mouse.column < h.col_end
                            })
                            .map(|h| h.path.clone());
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                // Text selection, not a click — disarm both activations.
                self.pending_drawer_click = None;
                self.pending_link_click = None;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(target) = self.pending_drawer_click.take() {
                    self.pending_link_click = None;
                    if !self.overlay_active() {
                        match target {
                            DrawerTarget::Group(id) => self.toggle_tool_group(&id),
                            DrawerTarget::Tool(id) => {
                                self.focus_drawer(id.clone());
                                self.toggle_drawer(&id);
                            }
                        }
                    }
                } else if let Some(path) = self.pending_link_click.take() {
                    if !self.overlay_active()
                        && self.link_hits.iter().any(|h| {
                            h.path == path
                                && h.row == mouse.row
                                && mouse.column >= h.col_start
                                && mouse.column < h.col_end
                        })
                    {
                        return Some(Action::OpenFile(path));
                    }
                }
            }
            _ => {}
        }
        None
    }

    fn update(&mut self, action: &Action) -> Option<Action> {
        if matches!(action, Action::NewSession) {
            self.clear_for_new_session();
            return None;
        }
        match action {
            Action::BeamReady { url } => {
                self.push_beam(url);
                return None;
            }
            Action::ComponentAnswerResult {
                component_id,
                answer,
                result,
            } => {
                let submitted = self.answer_in_flight.remove(component_id);
                // Only the mount that submitted the answer may settle; a
                // replacement card stays answerable. Errors leave the card
                // unresolved so the operator can answer again.
                if result.is_err() && self.input.is_empty() {
                    if let ComponentAnswer::Choice {
                        other: Some(text), ..
                    } = answer
                    {
                        self.input = text.clone();
                    }
                }
                if result.is_ok()
                    && submitted.is_some()
                    && submitted == self.answer_mounts.get(component_id).copied()
                    && self.settle_answer(component_id, answer)
                {
                    self.scroll_back = 0;
                }
                return None;
            }
            Action::ComposerInsert(text) => {
                self.insert_at_cursor(text);
                self.reset_history_nav();
                self.menu_sel = 0;
                self.mention_sel = 0;
                return None;
            }
            Action::DictationStart { id, toggle } => {
                self.dictation.id = Some(*id);
                self.dictation.phase = DictationPhase::Starting;
                self.dictation.levels.clear();
                self.dictation.started_at = Some(Instant::now());
                self.dictation.toggle = *toggle;
                return None;
            }
            Action::DictationCaptureStarted { id } if self.dictation.accepts(*id) => {
                if self.dictation.phase == DictationPhase::Starting {
                    self.dictation.phase = DictationPhase::Recording;
                    self.dictation.started_at = Some(Instant::now());
                }
                return None;
            }
            Action::DictationLevel { id, level } if self.dictation.accepts(*id) => {
                if matches!(
                    self.dictation.phase,
                    DictationPhase::Starting | DictationPhase::Recording
                ) {
                    self.dictation.phase = DictationPhase::Recording;
                    self.dictation.levels.push_back(level.clamp(0.0, 1.0));
                    while self.dictation.levels.len() > 240 {
                        self.dictation.levels.pop_front();
                    }
                }
                return None;
            }
            Action::DictationStop { id } if self.dictation.accepts(*id) => {
                if matches!(
                    self.dictation.phase,
                    DictationPhase::Starting | DictationPhase::Recording
                ) {
                    self.dictation.phase = DictationPhase::Transcribing;
                }
                return None;
            }
            Action::DictationCaptured { id, audio } if self.dictation.accepts(*id) => {
                if audio.is_ok() {
                    self.dictation.phase = DictationPhase::Transcribing;
                } else {
                    self.dictation.reset();
                }
                return None;
            }
            Action::DictationTranscribed { id, transcript } if self.dictation.accepts(*id) => {
                if transcript.is_err() {
                    self.dictation.reset();
                }
                return None;
            }
            Action::DictationInsert { id, text, send } if self.dictation.accepts(*id) => {
                let cursor = self.cursor_byte();
                let before = self.input[..cursor].chars().next_back();
                let next = text.chars().next();
                if dictation_needs_separator(before, next) {
                    self.insert_at_cursor(" ");
                }
                self.insert_at_cursor(text);
                let cursor = self.cursor_byte();
                let before = self.input[..cursor].chars().next_back();
                let after = self.input[cursor..].chars().next();
                if dictation_needs_separator(before, after) {
                    self.insert_at_cursor(" ");
                }
                self.reset_history_nav();
                self.menu_sel = 0;
                self.mention_sel = 0;
                self.dictation.reset();
                if *send && !self.overlay_active() {
                    return self.submit_composer(KeyCode::Enter, KeyModifiers::NONE);
                }
                return None;
            }
            Action::DictationCancel { id } if self.dictation.accepts(*id) => {
                self.dictation.reset();
                return None;
            }
            _ => {}
        }

        if matches!(
            action,
            Action::InterruptTurn | Action::InterruptAndSend { .. }
        ) {
            // A stop request is an operator control barrier. App creates the
            // model-change barrier directly so it can retain the exact
            // generation that a later successful save is allowed to release.
            self.pause_queued_prompts_for_interrupt();
        }

        // Imported commands are explicit intent, never ordinary queued text.
        // A busy race or model-pin rejection must require a fresh invocation,
        // not accidentally drain the slash text as an unexpanded prompt.
        let rejected_project_command = match action {
            Action::TurnSendFailed {
                submission_id,
                prompt,
                err,
            } if self.project_command_submission == Some(*submission_id) => {
                Some((*submission_id, prompt, err.as_str(), false))
            }
            Action::TurnSessionBusy {
                submission_id,
                prompt,
                ..
            } if self.project_command_submission == Some(*submission_id) => {
                Some((*submission_id, prompt, "session is still working", true))
            }
            _ => None,
        };
        if let Some((submission_id, prompt, error, busy)) = rejected_project_command {
            if !self.rollback_optimistic_user(submission_id, prompt) {
                return None;
            }
            self.project_command_submission = None;
            self.busy = busy;
            if !busy {
                self.observed_turn_id = None;
                self.settle_pending_steers();
                // Definite refusal leaves no turn to settle a pre-ACK stop.
                // A separately pending model save still owns its barrier.
                self.clear_non_model_queue_pause();
            }
            if self.input.is_empty() {
                self.input = prompt.clone();
                self.cursor = None;
            }
            self.turns.push(Turn::Notice(format!("Project command {prompt} could not start — {}. Invoke it again when the session is idle.", errfmt::humanize(error))));
            self.scroll_back = 0;
            return None;
        }

        // The turn (or its session mint) never reached the daemon, even after
        // the blip-retry window: unwind the spinner, say so in the transcript,
        // and put the prompt back in the composer so nothing typed is lost.
        if let Action::TurnSendFailed {
            submission_id,
            prompt,
            err,
        } = action
        {
            if !self.rollback_optimistic_user(*submission_id, prompt) {
                return None;
            }
            self.observed_turn_id = None;
            self.settle_pending_steers();
            self.busy = false;
            // Definite pre-execution rejection is not a failed turn. A pre-ACK
            // stop/uncertainty owner is moot because no request exists, but an
            // independently layered model save remains authoritative.
            self.clear_non_model_queue_pause();
            let model_pin_pending = self.queued_prompts_model_generation.is_some();
            let msg = errfmt::humanize(err);
            let prefix = if errfmt::is_connect_shaped(err) {
                "couldn't reach the daemon"
            } else {
                "turn could not start"
            };
            let recovery = if model_pin_pending {
                "Your prompt is first in the queue behind the model pin."
            } else {
                "Your prompt is back in the composer."
            };
            self.turns.push(Turn::Notice(format!(
                "{} {prefix} — {msg}\n\n{recovery}",
                g("⚠", "!")
            )));
            if model_pin_pending {
                self.queued_prompts.push_front(prompt.clone());
                let insert_at = self
                    .turns
                    .iter()
                    .position(|turn| matches!(turn, Turn::Queued(_)))
                    .unwrap_or(self.turns.len());
                self.turns.insert(insert_at, Turn::Queued(prompt.clone()));
            } else {
                if !self.input.is_empty() {
                    let draft = std::mem::take(&mut self.input);
                    self.queued_prompts.push_back(draft.clone());
                    self.turns.push(Turn::Queued(draft));
                }
                self.input = prompt.clone();
                self.cursor = None;
            }
            self.scroll_back = 0;
            return None;
        }
        if let Action::TurnSessionBusy {
            submission_id,
            prompt,
            ..
        } = action
        {
            if !self.rollback_optimistic_user(*submission_id, prompt) {
                return None;
            }
            // The prior operation still owns this session. Preserve the rejected
            // root prompt ahead of follow-ups so the authoritative finish drains
            // the operator's original FIFO order without another Enter.
            self.busy = true;
            self.input.clear();
            self.cursor = None;
            self.queued_prompts.push_front(prompt.clone());
            let insert_at = self
                .turns
                .iter()
                .position(|turn| matches!(turn, Turn::Queued(_)))
                .unwrap_or(self.turns.len());
            self.turns.insert(insert_at, Turn::Queued(prompt.clone()));
            // App owns the single replace-in-place status notice. Do not add a
            // transcript error/advisor row for this expected admission race.
            self.scroll_back = 0;
            return None;
        }
        if let Action::TurnAccepted {
            submission_id,
            turn_id,
        } = action
        {
            if self.pending_submission_id == Some(*submission_id) {
                let finished_before_ack = self
                    .finished_while_awaiting_ack
                    .iter()
                    .find_map(|(finished_id, status)| (finished_id == turn_id).then_some(*status));
                let newer_observed_active =
                    finished_before_ack.is_some() && self.has_newer_active_observed_turn(*turn_id);
                if finished_before_ack.is_some() {
                    self.pending_submission_id = None;
                    self.accepted_submission_id = None;
                    self.accepted_turn_id = None;
                    if !newer_observed_active {
                        self.observed_turn_id = None;
                        self.settle_pending_steers();
                        self.busy = false;
                    }
                } else {
                    // Keep the tag through the matching TurnFinished so an
                    // already-queued resume probe cannot replace this admitted
                    // turn with a pre-turn snapshot after HTTP acknowledgement.
                    self.accepted_submission_id = Some(*submission_id);
                    self.accepted_turn_id = Some(*turn_id);
                }
                self.finished_while_awaiting_ack.clear();
                if let Some(status) = finished_before_ack.filter(|_| !newer_observed_active) {
                    if let Some(next) = self.submit_next_queued_prompt() {
                        return Some(next);
                    }
                    if self.queued_prompts_paused && !self.queued_prompts.is_empty() {
                        let outcome = match status {
                            AgentTurnStatus::Cancelled => "interrupted",
                            AgentTurnStatus::Failed => "failed",
                            AgentTurnStatus::Completed => "completed",
                            AgentTurnStatus::Queued | AgentTurnStatus::Running => "stopped",
                        };
                        return Some(Action::Status(format!(
                            "turn {outcome} · {} queued message(s) paused · Enter runs next",
                            self.queued_prompts.len()
                        )));
                    }
                }
            }
            return None;
        }
        // The request connected, but the final HTTP outcome was lost. The
        // daemon may already have accepted/executed it, so restoring the prompt
        // would invite a duplicate browser action, write, or purchase.
        if let Action::TurnOutcomeUnknown {
            submission_id, err, ..
        } = action
        {
            if self.pending_submission_id != Some(*submission_id) {
                return None;
            }
            self.pending_submission_id = None;
            self.accepted_submission_id = None;
            self.accepted_turn_id = None;
            self.finished_while_awaiting_ack.clear();
            self.pause_queued_prompts_for_recovery();
            // HTTP acknowledgement and the authoritative session stream are
            // independent. A TurnStarted may already have arrived, or the
            // daemon may still be executing even though the ACK socket closed.
            // Keep the composer latched until TurnFinished or App's fenced
            // session probe proves the operation is idle.
            self.busy = true;
            self.turns.push(Turn::Notice(format!(
                "{} turn acknowledgement was interrupted — {}\n\nOcean is checking the session before allowing another submission.",
                g("⚠", "!"),
                errfmt::humanize(err)
            )));
            self.scroll_back = 0;
            return None;
        }
        if let Action::PendingPermissions(permissions) = action {
            let pending: HashSet<_> = permissions.iter().map(|p| p.permission_id).collect();
            self.turns.retain(|turn| {
                !matches!(turn, Turn::Permission { permission_id, resolved: None, .. }
                    if !pending.contains(permission_id))
            });
            // The registry returns newest first. Append recovered cards oldest first.
            for permission in permissions.iter().rev() {
                self.show_permission(
                    permission.permission_id,
                    Some(permission.request_id),
                    &permission.tool,
                    &permission.reason,
                    &permission.args,
                    permission.can_always_allow,
                );
            }
            return None;
        }
        // Permission traffic rides the GLOBAL event stream, not the agent one.
        if let Action::OceanEvent(env) = action {
            match &env.event {
                OceanEvent::PermissionRequest {
                    tool,
                    reason,
                    args,
                    can_always_allow,
                    ..
                } => {
                    if let Some(pid) = env.permission_id {
                        self.show_permission(
                            pid,
                            env.request_id,
                            tool,
                            reason,
                            args,
                            *can_always_allow,
                        );
                    }
                }
                OceanEvent::PermissionDecision {
                    allowed,
                    reason,
                    device,
                } => {
                    if let Some(pid) = env.permission_id {
                        let answer =
                            permission_answer(*allowed, reason.as_deref(), device.as_deref());
                        self.resolve_permission(pid, *allowed, answer);
                    }
                }
                OceanEvent::TurnFinished { .. }
                | OceanEvent::Cancelled { .. }
                | OceanEvent::Error { .. } => {
                    if let Some(request_id) = env.request_id {
                        self.turns.retain(|turn| {
                            !matches!(turn, Turn::Permission { request_id: Some(id), resolved: None, .. }
                                if *id == request_id)
                        });
                    }
                }
                OceanEvent::DeviceChange {
                    what,
                    name,
                    sign_in,
                } => {
                    let happened = match what {
                        DeviceChangeKind::Waiting => "A device asks to connect",
                        DeviceChangeKind::Connected => "Device connected",
                        DeviceChangeKind::Removed => "Device removed",
                    };
                    let answer = match what {
                        DeviceChangeKind::Waiting => ". Answer it with /connect",
                        DeviceChangeKind::Connected | DeviceChangeKind::Removed => "",
                    };
                    self.turns.push(Turn::Notice(sanitize_line(&format!(
                        "{happened}: {name}, signed in as {sign_in}{answer}"
                    ))));
                }
                _ => {}
            }
            return None;
        }
        if let Action::AgentEvent(evt) = action {
            match evt.as_ref() {
                AgentTurnEvent::SteeringDelivered { steer_id, text, .. } => {
                    self.mark_steer_delivered(steer_id, text);
                }
                AgentTurnEvent::TurnStarted { turn_id, model, .. } => {
                    // A fresh turn invalidates the previous throughput reading.
                    self.last_tok_per_s = None;
                    self.last_provider_footprint = None;
                    // …and any reconnect or queue notice from the turn before it.
                    self.retry_status = None;
                    self.waiting_status = None;
                    // The event can come twice, and the calls after it count once.
                    if self.observed_turn_id != Some(*turn_id) {
                        self.native_steps = native_steps::NativeSteps::of_new_turn();
                    }
                    self.provider_wait = None;
                    if let Some(m) = model {
                        self.model = Some(m.clone());
                    }
                    if self.observed_turn_id.is_some_and(|prev| prev != *turn_id)
                        || self.accepted_turn_id.is_some_and(|prev| prev != *turn_id)
                    {
                        self.settle_pending_steers();
                    }
                    self.observed_turn_id = Some(*turn_id);
                    self.busy = true;
                }
                // Failover honesty (OCEAN-275): the daemon rerouted this turn to
                // a different model than requested. Say so in the transcript (the
                // status line alone is easy to miss) and update the pill to the
                // model actually answering.
                AgentTurnEvent::ModelRerouted {
                    requested,
                    effective,
                    reason,
                    ..
                } => {
                    self.model = Some(effective.clone());
                    let line = notices::model_rerouted(requested, effective, reason);
                    self.turns.push(Turn::Aside(line));
                }
                AgentTurnEvent::AccountSwitched {
                    provider,
                    from,
                    to,
                    reason,
                    ..
                } => {
                    let line = notices::account_switched(provider, from, to, reason);
                    self.turns.push(Turn::Aside(line));
                }
                AgentTurnEvent::HookRan { message, .. } => {
                    self.push_line(message);
                }
                AgentTurnEvent::Notice { message, .. } => {
                    self.turns.push(Turn::Aside(sanitize_line(message)));
                }
                // Network honesty: the turn is alive but reconnecting. Show it in
                // the status row instead of the bare "working" that made a
                // degraded link look like a hung agent.
                AgentTurnEvent::ProviderRetrying {
                    attempt,
                    max_attempts,
                    reason,
                    ..
                } => {
                    self.retry_status =
                        Some(format!("reconnecting {attempt}/{max_attempts} — {reason}"));
                }
                // Transient queue status, like a retry: no transcript card.
                AgentTurnEvent::ProviderWaiting {
                    phase,
                    elapsed_s,
                    ahead,
                    ..
                } => {
                    let ahead = ahead
                        .as_deref()
                        .map(|bucket| format!(", ahead: {bucket}"))
                        .unwrap_or_default();
                    self.waiting_status = match phase.as_str() {
                        "over" => None,
                        "folder" => Some(format!(
                            "the disk with this folder does not answer ({elapsed_s}s)"
                        )),
                        _ => Some(format!(
                            "waiting for local model ({phase}, {elapsed_s}s{ahead})"
                        )),
                    };
                }
                AgentTurnEvent::AssistantTextDelta { delta, .. } => {
                    // Progress: whatever we were retrying or queued for went through.
                    self.retry_status = None;
                    self.waiting_status = None;
                    self.push_assistant(delta)
                }
                AgentTurnEvent::ThinkingDelta { delta, .. } => {
                    self.retry_status = None;
                    self.waiting_status = None;
                    self.push_thinking(delta)
                }
                AgentTurnEvent::ToolCallStarted {
                    call,
                    started_at_ms,
                    ..
                } => {
                    // A tool call is progress too, and often a model's first output.
                    self.retry_status = None;
                    self.waiting_status = None;
                    // A new connection starts with the calls that are running, and
                    // events that are replayed can tell of one that was read.
                    let was_read = started_at_ms
                        .zip(self.calls_until)
                        .is_some_and(|(started, until)| started <= until);
                    if was_read || self.tool_by_id(&call.id).is_some() {
                        return None;
                    }
                    let live = LiveCall {
                        started_at_ms: *started_at_ms,
                        output: LiveOutput::default(),
                    };
                    let (name, args) = (call.name.to_string(), call.args_json.clone());
                    self.native_steps.add(&name);
                    let card = Turn::tool(call.id.clone(), name, args, Some(live));
                    self.turns.push(card);
                }
                AgentTurnEvent::ToolCallChunk {
                    call_id,
                    offset,
                    chunk,
                    ..
                } => {
                    if let Some(Turn::Tool {
                        live: Some(live), ..
                    }) = self.tool_by_id(call_id)
                    {
                        live.output.add(*offset, chunk, LIVE_OUTPUT_KEPT);
                    }
                }
                AgentTurnEvent::ToolCallFinished {
                    call_id, result, ..
                } => {
                    let ok = result.ok;
                    if let Some(Turn::Tool {
                        status,
                        output,
                        live,
                        ..
                    }) = self.tool_by_id(call_id)
                    {
                        *status = if ok { ToolStatus::Ok } else { ToolStatus::Err };
                        *output = result.output.clone();
                        *live = None;
                    }
                }
                AgentTurnEvent::ComponentRender {
                    component_id,
                    kind,
                    props,
                    replace,
                    ..
                } => {
                    let pinned = props
                        .get("pinned")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if *replace {
                        if self.pinned.as_ref().is_some_and(
                            |turn| matches!(turn, Turn::Component { id, .. } if id == component_id),
                        ) {
                            self.pinned = None;
                        }
                        self.turns.retain(|turn| {
                            !matches!(turn, Turn::Component { id, .. } if id == component_id)
                        });
                    }
                    if pinned {
                        self.pinned = Some(Turn::Component {
                            id: component_id.clone(),
                            kind: kind.clone(),
                            props: props.clone(),
                            resolved: None,
                        });
                        // A fresh agent pin is intentional; reveal it even if a
                        // previous pinned artifact was hidden by the operator.
                        self.pinned_visible = true;
                    } else {
                        self.turns.push(Turn::Component {
                            id: component_id.clone(),
                            kind: kind.clone(),
                            props: props.clone(),
                            resolved: None,
                        });
                    }
                    if ANSWERABLE_KINDS.contains(&kind.as_str()) {
                        // A new mount must not be settled by the previous
                        // mount's answer, and a re-render resets cursor focus.
                        self.answer_in_flight.remove(component_id);
                        self.confirm_focus.remove(component_id);
                        self.choice_cursor.remove(component_id);
                        self.stamp_answer(component_id);
                    } else {
                        self.forget_answer(component_id);
                    }
                }
                AgentTurnEvent::ComponentUnmount { component_id, .. } => {
                    if self.pinned.as_ref().is_some_and(
                        |p| matches!(p, Turn::Component { id, .. } if id == component_id),
                    ) {
                        self.pinned = None;
                    }
                    self.turns.retain(
                        |turn| !matches!(turn, Turn::Component { id, .. } if id == component_id),
                    );
                    self.forget_answer(component_id);
                }
                AgentTurnEvent::TurnFinished {
                    turn_id,
                    status,
                    error,
                    tokens_per_second,
                    total_tokens,
                    ..
                } => {
                    // The turn is over either way — a reconnect notice must not
                    // outlive it and imply the next turn is struggling too.
                    self.retry_status = None;
                    self.waiting_status = None;
                    let matches_accepted_submission = self.accepted_turn_id == Some(*turn_id);
                    let authoritative_finish = self.turn_finished_resolves_activity(*turn_id);
                    if matches_accepted_submission {
                        self.pending_submission_id = None;
                        self.accepted_submission_id = None;
                        self.accepted_turn_id = None;
                    } else if self.pending_submission_id.is_some()
                        && self.accepted_submission_id.is_none()
                    {
                        self.finished_while_awaiting_ack.push((*turn_id, *status));
                        if self.finished_while_awaiting_ack.len() > 4 {
                            self.finished_while_awaiting_ack.remove(0);
                        }
                    }
                    if authoritative_finish {
                        self.observed_turn_id = None;
                        // A steer the turn never reported delivered must not stay
                        // pending after the turn ends.
                        self.settle_pending_steers();
                        self.busy = false;
                    }
                    self.last_tok_per_s = *tokens_per_second;
                    self.last_provider_footprint = *total_tokens;
                    let cancelled = matches!(status, ocean_agent_sdk::AgentTurnStatus::Cancelled);
                    let failed = matches!(status, ocean_agent_sdk::AgentTurnStatus::Failed)
                        || error.is_some();
                    if cancelled {
                        self.turns.push(Turn::Interrupted);
                    } else if let Some(note) = self.wait_note(*turn_id) {
                        self.turns.push(Turn::ErrorNotice { note });
                        // What is queued follows once that turn has gone on.
                        return None;
                    } else if failed {
                        self.turns.push(story::failed(error.as_deref()));
                    }
                    if cancelled || failed {
                        self.pause_queued_prompts_for_terminal();
                        if !self.busy && !self.queued_prompts.is_empty() {
                            let outcome = if cancelled { "interrupted" } else { "failed" };
                            return Some(Action::Status(format!(
                                "turn {outcome} · {} queued message(s) paused · Enter runs next",
                                self.queued_prompts.len()
                            )));
                        }
                    } else {
                        if self.queued_prompts_pause_owner == QueuePauseOwner::Interrupt {
                            // The stop lost the race to a clean completion. Keep
                            // the operator's no-more-work intent, but convert it
                            // to the terminal barrier that empty Enter can
                            // explicitly release instead of leaving an
                            // unreleasable Interrupt owner behind.
                            self.pause_queued_prompts_for_terminal();
                            if !self.queued_prompts.is_empty() {
                                return Some(Action::Status(format!(
                                    "turn completed before interrupt · {} queued message(s) paused · Enter runs next",
                                    self.queued_prompts.len()
                                )));
                            }
                        } else {
                            if self.queued_prompts_pause_owner == QueuePauseOwner::Recovery {
                                self.clear_non_model_queue_pause();
                            }
                            if let Some(next) = self.submit_next_queued_prompt() {
                                return Some(next);
                            }
                        }
                    }
                }
                AgentTurnEvent::Extension {
                    extension, payload, ..
                } if extension == "advisor" => self.push_advisor(payload),
                AgentTurnEvent::Extension {
                    extension, payload, ..
                } if extension == ocean_core::wake::EVENT => {
                    let why = payload["why"].as_str().unwrap_or_default();
                    self.turns.push(Turn::Woken(why.to_owned()));
                }
                AgentTurnEvent::Extension {
                    extension, payload, ..
                } if extension == "ocean.local_only" => {
                    if let Some(text) = payload["text"].as_str() {
                        self.turns.push(Turn::Notice(sanitize_line(text)));
                    }
                }
                AgentTurnEvent::Extension {
                    extension, payload, ..
                } => self.hear_provider_wait(extension, payload),
                _ => {}
            }
        }
        None
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        // Never leak placements from an earlier viewport when this frame exits
        // early or switches to an empty transcript.
        self.image_placements.clear();
        // Composer grows with its content — explicit ⌃J lines AND soft-wrapped
        // rows of long lines (typing past the right edge used to just clip:
        // the words kept landing but never showed). Capped so the transcript
        // keeps the room; past the cap the composer scrolls to the cursor.
        self.drop_idle_denial();
        let denial_waits = self.denial_waits();
        let usable = (area.width.saturating_sub(2)).max(1) as usize;
        let c = self.cursor_byte();
        let cursor_line_idx = self.input[..c].matches('\n').count();
        let input_rows: u16 = self
            .input
            .split('\n')
            .enumerate()
            .map(|(i, l)| {
                // The block cursor occupies one extra cell on its logical line, so
                // a line exactly at the width still wraps its cursor visibly.
                let visual_w = UnicodeWidthStr::width(l) + usize::from(i == cursor_line_idx);
                (visual_w.max(1)).div_ceil(usable) as u16
            })
            .sum::<u16>()
            .max(1);
        let input_lines = if self.dictation.replaces_composer() {
            4.min((area.height / 2).max(1))
        } else if let Some(denial) = &self.denial {
            let rows = denial.rows(area.width, denial_waits);
            rows.min(8).min((area.height / 2).max(1))
        } else {
            input_rows.min(8).min((area.height / 2).max(1))
        };
        let pinned_lines: u16 = if self.pinned.is_some() && self.pinned_visible {
            // A pinned component gets 3-5 rows depending on kind
            match self.pinned.as_ref() {
                Some(Turn::Component { kind, .. }) => match kind.as_str() {
                    "timeline" => 6u16.min(area.height / 4),
                    "table" | "file_tree" => 8u16.min(area.height / 3),
                    "chart" | "stat" => 5u16.min(area.height / 4),
                    _ => 3u16.min(area.height / 5),
                },
                _ => 3u16.min(area.height / 5),
            }
        } else {
            0
        };
        let composer_lines = input_lines + 1 + self.wait_rows();
        let constraints: Vec<Constraint> = if pinned_lines > 0 {
            vec![
                Constraint::Min(3),
                Constraint::Length(pinned_lines),
                Constraint::Length(composer_lines),
            ]
        } else {
            vec![Constraint::Min(3), Constraint::Length(composer_lines)]
        };
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints(constraints)
            .split(area);
        let (transcript_area, composer_area) = if pinned_lines > 0 {
            (chunks[0], chunks[2])
        } else {
            (chunks[0], chunks[1])
        };
        let composer_area = self.draw_wait(frame, composer_area);

        let transcript_area = helpers::draw(frame, transcript_area, &self.helpers);

        // Command palette state for this frame (empty unless in `/`-mode, and
        // suppressed while the ⌃R search overlay owns the screen). Clamp the
        // selection cursor in case the match set shrank since last keypress.
        let menu = if self.search.is_some() {
            Vec::new()
        } else {
            self.slash_matches()
        };
        if !menu.is_empty() {
            self.menu_sel = self.menu_sel.min(menu.len() - 1);
        }
        let mentions = self.mention_matches();

        // ── transcript panel in the CTRL skin ────────────────────────────────
        // Title-less, pill-less chrome: the app title bar + breadcrumb already
        // identify this pane, and the bound model lives on the bottom status
        // row — a panel pill duplicated it.
        let body = panel::draw(frame, transcript_area, "", None, self.focused);

        // ── pinned component (between transcript and composer) ───────────────
        let focused_confirm = self.focused_confirm();
        let focused_choice = self.focused_choice();
        let card_focus_of =
            |id: &str, kind: &str, resolved: &Option<ComponentAnswer>| -> Option<CardFocus> {
                if resolved.is_some() {
                    return None;
                }
                match kind {
                    "confirm" => focused_confirm
                        .as_ref()
                        .filter(|(fid, _)| fid == id)
                        .map(|(_, yes)| CardFocus::Confirm(*yes)),
                    "choice" => focused_choice
                        .as_ref()
                        .filter(|(fid, _)| fid == id)
                        .map(|(_, cursor)| CardFocus::Choice(cursor.clone())),
                    _ => None,
                }
            };
        if let Some(Turn::Component {
            id,
            kind,
            props,
            resolved,
        }) = &self.pinned
        {
            if pinned_lines > 0 {
                let pinned_area = chunks[1];
                let focus = card_focus_of(id, kind, resolved);
                let pinned_rows =
                    component_lines(kind, props, pinned_area.width as usize, focus.as_ref());
                let max_rows = (pinned_lines as usize).saturating_sub(1).max(1);
                let trimmed: Vec<Line> = if pinned_rows.len() > max_rows {
                    let mut t = pinned_rows[..max_rows].to_vec();
                    t.push(Line::from(Span::styled(
                        format!("  {} pinned, scroll for more", g("┄", "..")),
                        Style::default().fg(theme::COMMENT),
                    )));
                    t
                } else {
                    pinned_rows
                };
                frame.render_widget(
                    Paragraph::new(trimmed)
                        .block(Block::default().style(Style::default().bg(theme::BG_DARK))),
                    pinned_area,
                );
            }
        }

        // Number only Markdown entries so tool and queue changes do not shift
        // their cache slots. The cached lines are independent of viewport size.
        let md = &mut self.md;
        let mut markdown_slot = 0;
        let tools_expanded = self.tools_expanded;
        let busy = self.busy;
        let now_ms = unix_ms();
        self.painted_clock = clock_text(&self.turns, busy, now_ms);
        let n_turns = self.turns.len();
        let tool_groups = tool_groups(&self.turns);
        let mut tool_group_for_turn = vec![None; n_turns];
        for (group_index, group) in tool_groups.iter().enumerate() {
            if group.tool_indices.len() > 1 {
                for turn_index in &group.tool_indices {
                    tool_group_for_turn[*turn_index] = Some(group_index);
                }
            }
        }
        let mut lines: Vec<Line> = Vec::new();
        // Per-frame record of each group/tool header's logical-line index, used
        // after wrapping + scroll to build the mouse hit map (`self.drawer_hits`).
        let mut drawer_header_lines: Vec<(DrawerTarget, usize)> = Vec::new();
        // The logical lines of each approval card that still waits, and whether it
        // can be allowed for the run.
        let mut approval_lines: Vec<(PermissionId, bool, Range<usize>)> = Vec::new();
        // Safe documentation links are recorded by logical line/span while the
        // transcript is assembled, then projected through Ratatui's exact wrap.
        let mut logical_links: Vec<LogicalLink> = Vec::new();
        // Local image refs reserve bounded rows in the same logical transcript;
        // their pixels are placed out of band after the frame is painted.
        let mut logical_images: Vec<LogicalImage> = Vec::new();
        let image_base = self
            .mention_root
            .as_deref()
            .unwrap_or_else(|| Path::new("."));
        // ── welcome empty-state: blank except a terse configuration condition
        // (set by the app only when no provider is configured). No branding,
        // no printed instructions — the `/` palette and /help carry discovery.
        if self.turns.is_empty() {
            if let Some(pline) = &self.welcome_provider_line {
                let vpad = (body.height.saturating_sub(1)) / 2;
                for _ in 0..vpad {
                    lines.push(Line::from(""));
                }
                lines.push(Line::from(Span::styled(
                    format!("  {pline}"),
                    Style::default().fg(theme::YELLOW),
                )));
            }
        }
        if let Some(older) = &self.older {
            lines.extend([older.line(), Line::from("")]);
        }
        for (ti, turn) in self.turns.iter().enumerate() {
            if let Some(group_index) = tool_group_for_turn[ti] {
                let group = &tool_groups[group_index];
                let group_open =
                    tools_expanded || self.expanded_tool_groups.contains(&group.root.0);
                if ti == group.start {
                    let (running, done, failed) = tool_group_counts(group, &self.turns);
                    let disc = if group_open {
                        g("▾", "v")
                    } else {
                        g("▸", ">")
                    };
                    // Keep the parent summary quiet: a single failed call must
                    // not paint the whole historical burst red forever. Status
                    // segments carry their own text + color, and confirmed tool
                    // failures use warning-orange while turn-level failures keep
                    // the stronger red semantic.
                    let mut summary = vec![
                        Span::styled(format!("  {disc} "), Style::default().fg(theme::EDGE)),
                        Span::styled(
                            format!("tools · {}", group.tool_indices.len()),
                            Style::default().fg(theme::FG),
                        ),
                    ];
                    // Severity order is deliberate: narrow panes retain the
                    // failed/running truth before lower-priority done counts.
                    if failed > 0 {
                        summary.push(Span::styled(
                            format!(" · {failed} failed"),
                            Style::default().fg(theme::ORANGE),
                        ));
                    }
                    let mut live = group.tool_indices.iter().rev();
                    let live = live.find_map(|index| live_call(&self.turns[*index], busy));
                    if running > 0 {
                        let elapsed = live.map_or(String::new(), |live| live.elapsed(now_ms));
                        summary.push(Span::styled(
                            format!(" · {running} running{elapsed}"),
                            Style::default().fg(theme::YELLOW),
                        ));
                    }
                    if done > 0 {
                        summary.push(Span::styled(
                            format!(" · {done} done"),
                            Style::default().fg(theme::GREEN),
                        ));
                    }
                    let mut cells_left = body.width as usize;
                    for span in &mut summary {
                        let width = UnicodeWidthStr::width(span.content.as_ref());
                        if width <= cells_left {
                            cells_left -= width;
                        } else {
                            span.content =
                                truncate_to_width(span.content.as_ref(), cells_left).into();
                            cells_left = 0;
                        }
                    }
                    summary.retain(|span| !span.content.is_empty());
                    drawer_header_lines
                        .push((DrawerTarget::Group(group.root.clone()), lines.len()));
                    lines.push(Line::from(summary));
                    if !group_open {
                        lines.extend(
                            live.and_then(|live| live.last_line("    ", body.width as usize)),
                        );
                        lines.push(Line::from(""));
                    }
                }
                if !group_open {
                    continue;
                }
            }
            match turn {
                Turn::User(s) => {
                    let style = Style::default().fg(theme::CYAN);
                    let mark = Span::styled(g("❯ ", "> "), style);
                    lines.extend(typed_lines(mark, s, style.add_modifier(Modifier::BOLD)));
                }
                Turn::Queued(s) => {
                    let style = Style::default().fg(theme::COMMENT);
                    let mark = Span::styled(g("◌ ", "~ "), style);
                    let text = format!("{s}  · queued");
                    lines.extend(typed_lines(mark, &text, style.add_modifier(Modifier::DIM)));
                }
                Turn::Steer { text, pending, .. } => {
                    let mut style = Style::default().fg(theme::COMMENT);
                    let mut text = text.clone();
                    if *pending {
                        style = style.add_modifier(Modifier::DIM);
                        text.push_str("  · pending");
                    }
                    let mark = format!("{}steering: ", g("↳ ", "-> "));
                    lines.extend(typed_lines(Span::styled(mark, style), &text, style));
                }
                Turn::Woken(why) => {
                    let style = Style::default().fg(theme::COMMENT);
                    let mark = format!("{}Ocean goes on: ", g("↻ ", "* "));
                    lines.extend(typed_lines(Span::styled(mark, style), why, style));
                }
                Turn::Task(task) => {
                    let style = Style::default().fg(theme::COMMENT);
                    let mark = format!("{}task from another chat: ", g("↳ ", "-> "));
                    lines.extend(typed_lines(Span::styled(mark, style), task, style));
                }
                Turn::Assistant(s) | Turn::Notice(s) => {
                    let rendered = md.render_at(markdown_slot, s);
                    markdown_slot += 1;
                    let mut block_lines = rendered.lines;
                    let mut block_links = rendered.links;
                    let mut block_images = kitty::reserve_markdown_images(
                        &mut block_lines,
                        &mut block_links,
                        &rendered.images,
                        image_base,
                        image_base,
                    );
                    let line_base = lines.len();
                    if let Some(root) = self.mention_root.as_deref() {
                        logical_links.extend(block_links.iter().filter_map(|link| {
                            Some(LogicalLink {
                                path: resolve_doc_link(root, &link.target)?,
                                line: line_base + link.line,
                                span: link.span,
                            })
                        }));
                    }
                    for image in &mut block_images {
                        image.line += line_base;
                    }
                    logical_images.extend(block_images);
                    lines.extend(block_lines);
                }
                Turn::Component {
                    id,
                    kind,
                    props,
                    resolved,
                } => {
                    if let Some(ComponentAnswer::Confirm(confirmed)) = resolved {
                        let confirmed = *confirmed;
                        let (mark, color) = if confirmed {
                            (g("✓", "+"), theme::GREEN)
                        } else {
                            (g("✗", "x"), theme::RED)
                        };
                        let text = props
                            .get("body")
                            .or_else(|| props.get("title"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let inner = (body.width as usize).saturating_sub(6).clamp(8, 48);
                        lines.push(Line::from(Span::styled(
                            format!(
                                "  ╭─ {} {}",
                                truncate_to_width(&sanitize_line(text), inner / 2),
                                "─".repeat(inner)
                            ),
                            Style::default().fg(theme::EDGE),
                        )));
                        lines.push(Line::from(vec![
                            Span::styled("  │ ", Style::default().fg(theme::EDGE)),
                            Span::styled(
                                format!(
                                    "{mark} {} — {}",
                                    if confirmed { "Confirmed" } else { "Declined" },
                                    sanitize_line(text)
                                ),
                                Style::default().fg(color),
                            ),
                        ]));
                        lines.push(Line::from(Span::styled(
                            format!("  ╰{}", "─".repeat(inner + 3)),
                            Style::default().fg(theme::EDGE),
                        )));
                    } else if let Some(ComponentAnswer::Choice { selected, other }) = resolved {
                        let question = props
                            .get("question")
                            .and_then(|value| value.as_str())
                            .unwrap_or("");
                        let inner = (body.width as usize).saturating_sub(6).clamp(8, 48);
                        let summary = truncate_to_width(
                            &sanitize_line(&choice_summary(props, selected, other.as_deref())),
                            inner,
                        );
                        lines.push(Line::from(Span::styled(
                            format!(
                                "  ╭─ {} {}",
                                truncate_to_width(&sanitize_line(question), inner / 2),
                                "─".repeat(inner)
                            ),
                            Style::default().fg(theme::EDGE),
                        )));
                        lines.push(Line::from(vec![
                            Span::styled("  │ ", Style::default().fg(theme::EDGE)),
                            Span::styled(summary, Style::default().fg(theme::GREEN)),
                        ]));
                        lines.push(Line::from(Span::styled(
                            format!("  ╰{}", "─".repeat(inner + 3)),
                            Style::default().fg(theme::EDGE),
                        )));
                    } else {
                        let focus = card_focus_of(id, kind, resolved);
                        let (component_lines, mut component_images) = component_projection(
                            kind,
                            props,
                            body.width as usize,
                            image_base,
                            focus.as_ref(),
                        );
                        let line_base = lines.len();
                        for image in &mut component_images {
                            image.line += line_base;
                        }
                        logical_images.extend(component_images);
                        lines.extend(component_lines);
                    }
                }
                Turn::Permission {
                    permission_id,
                    tool,
                    does,
                    card,
                    can_always_allow,
                    resolved,
                    ..
                } => {
                    // Approval card: loud while pending, quiet once decided.
                    match resolved {
                        None => {
                            let first = lines.len();
                            lines.extend(approval::card_lines(
                                tool,
                                does,
                                card,
                                *can_always_allow,
                                body.width,
                            ));
                            approval_lines.push((
                                *permission_id,
                                *can_always_allow,
                                first..lines.len(),
                            ));
                        }
                        Some((allowed, answer)) => {
                            let (mark, color) = if *allowed {
                                (g("✓", "+"), theme::GREEN)
                            } else {
                                (g("✗", "x"), theme::RED)
                            };
                            let line = sanitize_line(&format!("{answer}: {tool}"));
                            lines.push(Line::from(Span::styled(
                                format!("  {mark} {line}"),
                                Style::default().fg(color),
                            )));
                        }
                    }
                }
                Turn::Thinking(_) => {
                    // Collapsed mode shows thinking ONLY while it's the live
                    // tail of a busy turn (feedback that the model is working).
                    // Historical thinking markers between every tool call were
                    // half the transcript spam; ⌃O brings them all back.
                    if tools_expanded || (busy && ti + 1 == n_turns) {
                        lines.push(Line::from(Span::styled(
                            format!("  {} thinking", g("◌", "~")),
                            Style::default()
                                .fg(theme::COMMENT)
                                .add_modifier(Modifier::ITALIC),
                        )));
                    } else {
                        continue; // no separator row either
                    }
                }
                Turn::Tool {
                    id,
                    name,
                    args_json,
                    output,
                    status,
                    diff,
                    expanded,
                    ..
                } => {
                    let live = live_call(turn, busy);
                    // Each tool call is an independent drawer. A body is open
                    // when the per-call `expanded` OR the global ⌃O override is
                    // on; toggling one drawer never touches another.
                    let open = tools_expanded || *expanded;
                    let disc = if open { g("▾", "v") } else { g("▸", ">") };
                    let elapsed = live.map_or(String::new(), |live| live.elapsed(now_ms));
                    let (status_word, status_color) = match status {
                        ToolStatus::Running => ("running", theme::YELLOW),
                        ToolStatus::Ok => ("done", theme::GREEN),
                        // Tool-local failures are actionable warnings, not a
                        // fatal session state. Keep the explicit word while
                        // reserving persistent red for turn-level failures.
                        ToolStatus::Err => ("failed", theme::ORANGE),
                        ToolStatus::NotKept => ("result not kept", theme::COMMENT),
                    };
                    let status_word = format!("{status_word}{elapsed}");
                    // One NON-wrapping header row:
                    //   "  {disc} {name}[ · {preview}][ · {status}]"
                    // Reserve disclosure / name / status by terminal-cell width
                    // first, then let ONLY the preview truncate — so CJK/emoji
                    // args can never wrap the header (a wrap would invalidate
                    // the click hit map and break the one-row guarantee).
                    let width = body.width as usize;
                    let grouped = tool_group_for_turn[ti].is_some();
                    let prefix = if grouped {
                        format!("    {disc} ")
                    } else {
                        format!("  {disc} ")
                    };
                    let prefix_w = UnicodeWidthStr::width(prefix.as_str());
                    let sep = " · ";
                    let sep_w = UnicodeWidthStr::width(sep);
                    let status_w = UnicodeWidthStr::width(status_word.as_str());
                    let name_budget = width.saturating_sub(prefix_w + sep_w + status_w);
                    let name_disp = truncate_to_width(name, name_budget);
                    let name_w = UnicodeWidthStr::width(name_disp.as_str());
                    let reserved = prefix_w + name_w + sep_w + status_w + sep_w;
                    let preview_budget = width.saturating_sub(reserved);
                    let ell = g("…", "...");
                    let ell_w = UnicodeWidthStr::width(ell);
                    let preview_raw = humanize_preview(name, args_json);
                    let show_preview = !preview_raw.is_empty() && preview_budget >= ell_w;
                    let preview_disp = if show_preview {
                        truncate_to_width(&preview_raw, preview_budget)
                    } else {
                        String::new()
                    };
                    let mut header: Vec<Span> = Vec::new();
                    header.push(Span::styled(prefix, Style::default().fg(theme::EDGE)));
                    header.push(Span::styled(
                        name_disp,
                        Style::default().fg(theme::FG).add_modifier(Modifier::BOLD),
                    ));
                    if show_preview {
                        header.push(Span::styled(
                            format!("{sep}{preview_disp}"),
                            Style::default().fg(theme::COMMENT),
                        ));
                    }
                    header.push(Span::styled(
                        format!("{sep}{status_word}"),
                        Style::default().fg(status_color),
                    ));
                    // Hard width clamp: on very narrow panes the fixed parts
                    // (prefix + separators + status) can alone exceed the body
                    // width, and the status span is appended after budgeting —
                    // truncate the assembled spans by cell budget so the header
                    // can NEVER wrap to a second row (a wrap would invalidate
                    // the click hit map and break the one-row guarantee).
                    let mut cells_left = width;
                    for sp in header.iter_mut() {
                        let w = UnicodeWidthStr::width(sp.content.as_ref());
                        if w <= cells_left {
                            cells_left -= w;
                        } else {
                            sp.content = truncate_to_width(sp.content.as_ref(), cells_left).into();
                            cells_left = 0;
                        }
                    }
                    header.retain(|sp| !sp.content.is_empty());
                    // Focus highlight: reverse the complete header row.
                    if self.focused_drawer.as_ref() == Some(id) {
                        for sp in header.iter_mut() {
                            sp.style = sp.style.add_modifier(Modifier::REVERSED);
                        }
                    }
                    // Record the header's logical-line index for the mouse hit
                    // map BEFORE pushing, so the index points at the header row.
                    drawer_header_lines.push((DrawerTarget::Tool(id.clone()), lines.len()));
                    lines.push(Line::from(header));
                    if !open {
                        lines.extend(live.and_then(|live| live.last_line("      ", width)));
                    }

                    if open {
                        // Lossless, terminal-sanitized args section. Lines may
                        // wrap; the exact per-line hit map accounts for those
                        // wrapped rows. Skip null / empty-object payloads.
                        let has_args = !args_json.is_null()
                            && !(matches!(args_json, serde_json::Value::Object(o) if o.is_empty()));
                        if has_args {
                            let pretty = serde_json::to_string_pretty(args_json)
                                .unwrap_or_else(|_| args_json.to_string());
                            for l in pretty.lines() {
                                lines.push(Line::from(vec![
                                    Span::styled(
                                        "    ".to_string(),
                                        Style::default().fg(theme::EDGE),
                                    ),
                                    Span::styled(
                                        sanitize_line(l),
                                        Style::default().fg(theme::COMMENT).bg(theme::BG_DARK),
                                    ),
                                ]));
                            }
                        }
                        // Body rail bounded to the newest DRAWER_BODY_ROWS rows
                        // (diff for edit tools, streamed output otherwise), each
                        // clamped to one screen row. The earlier-rows marker
                        // paints ABOVE the tail — the omitted rows are
                        // chronologically older than every visible one.
                        match diff {
                            Some(rows) => {
                                let total = rows.len();
                                let hidden = total.saturating_sub(DRAWER_BODY_ROWS);
                                if hidden > 0 {
                                    lines.push(Line::from(Span::styled(
                                        format!("    {} {} earlier lines", g("┄", ".."), hidden),
                                        Style::default().fg(theme::COMMENT),
                                    )));
                                }
                                for row in &rows[hidden..] {
                                    lines.push(diff_line(row, width));
                                }
                            }
                            None => {
                                // Also of a call that never got a result.
                                let body_rows: Vec<&str> = match live_call(turn, true) {
                                    Some(live) => live.output.lines().collect(),
                                    None => output.lines().collect(),
                                };
                                if body_rows.is_empty() {
                                    if matches!(status, ToolStatus::Running) {
                                        lines.push(Line::from(Span::styled(
                                            "    (no output yet)".to_string(),
                                            Style::default().fg(theme::COMMENT),
                                        )));
                                    }
                                } else {
                                    let hidden = body_rows.len().saturating_sub(DRAWER_BODY_ROWS);
                                    // "    │ " gutter = 6 cells; clamp each line
                                    // to the rest so it costs exactly one row.
                                    let rail_w = width.saturating_sub(6);
                                    if hidden > 0 {
                                        lines.push(Line::from(Span::styled(
                                            format!(
                                                "    {} {} earlier lines",
                                                g("┄", ".."),
                                                hidden
                                            ),
                                            Style::default().fg(theme::COMMENT),
                                        )));
                                    }
                                    for l in &body_rows[hidden..] {
                                        let text = truncate_to_width(&sanitize_line(l), rail_w);
                                        lines.push(Line::from(vec![
                                            Span::styled(
                                                format!("    {} ", g("│", "|")),
                                                Style::default().fg(theme::EDGE),
                                            ),
                                            Span::styled(
                                                text,
                                                Style::default()
                                                    .fg(theme::COMMENT)
                                                    .bg(theme::BG_DARK),
                                            ),
                                        ]));
                                    }
                                }
                            }
                        }
                    }
                }
                Turn::Advisor {
                    note,
                    severity,
                    model,
                } => {
                    // Severity → theme accent: blocker red, concern amber,
                    // info muted. Rendered as a set-off card with a │ gutter.
                    let accent = match severity.as_str() {
                        "blocker" => theme::RED,
                        "concern" => theme::YELLOW,
                        _ => theme::COMMENT,
                    };
                    let sev = sanitize_line(severity);
                    let mut header: Vec<Span> = vec![Span::styled(
                        format!("  {} advisor ({sev})", g("⚑", "!")),
                        Style::default().fg(accent).add_modifier(Modifier::BOLD),
                    )];
                    if !model.is_empty() {
                        let san_model = sanitize_line(model);
                        header.push(Span::styled(
                            format!("  · {san_model}"),
                            Style::default()
                                .fg(theme::COMMENT)
                                .add_modifier(Modifier::DIM),
                        ));
                    }
                    lines.push(Line::from(header));
                    let notice_w = (body.width as usize).saturating_sub(2);
                    for l in note.lines() {
                        let sane = sanitize_line(l);
                        lines.push(Line::from(vec![
                            Span::styled(
                                format!("  {} ", g("▎", "|")),
                                Style::default().fg(accent),
                            ),
                            Span::styled(
                                clamp_line(&sane, notice_w),
                                Style::default().fg(theme::FG),
                            ),
                        ]));
                    }
                }
                Turn::ErrorNotice { note } => {
                    let notice_w = (body.width as usize).saturating_sub(2);
                    for l in note.lines() {
                        let sane = sanitize_line(l);
                        lines.push(Line::from(Span::styled(
                            format!("  {}", clamp_line(&sane, notice_w)),
                            Style::default().fg(theme::RED).add_modifier(Modifier::BOLD),
                        )));
                    }
                }
                Turn::Aside(text) => lines.push(Line::from(Span::styled(
                    clamp_line(
                        &format!("  {}", sanitize_line(text)),
                        usize::from(body.width),
                    ),
                    Style::default().fg(theme::COMMENT),
                ))),
                Turn::Interrupted => lines.push(Line::from(Span::styled(
                    "  interrupted",
                    Style::default()
                        .fg(theme::COMMENT)
                        .add_modifier(Modifier::DIM),
                ))),
                Turn::InterruptedSent(prompt) => {
                    let sane = sanitize_line(prompt);
                    let line = format!("  {} interrupted — sent: {}", g("⏹", "[]"), sane);
                    lines.push(Line::from(Span::styled(
                        clamp_line(&line, (body.width as usize).saturating_sub(2)),
                        Style::default()
                            .fg(theme::COMMENT)
                            .add_modifier(Modifier::DIM),
                    )));
                }
            }
            // Grouped tool bursts own their spacing: a closed burst already
            // emitted one parent row + separator; an open burst keeps its nested
            // drawers tight and adds one separator only after the final tool.
            if let Some(group_index) = tool_group_for_turn[ti] {
                let group = &tool_groups[group_index];
                if ti + 1 == group.end {
                    lines.push(Line::from(""));
                }
                continue;
            }
            // Single-space standalone tool runs: a suppressed Thinking turn between tool
            // calls emits nothing (its arm `continue`s), so the NEXT VISIBLE
            // turn decides the gap — Tool -> hidden Thinking -> Tool stays
            // tight. Every other visible boundary keeps its blank separator.
            let next_visible_is_tool = self.turns[ti + 1..]
                .iter()
                .enumerate()
                .find_map(|(off, t)| match t {
                    Turn::Thinking(_) if !(tools_expanded || (busy && ti + 2 + off == n_turns)) => {
                        None
                    }
                    Turn::Tool { .. } => Some(true),
                    _ => Some(false),
                })
                .unwrap_or(false);
            if !(matches!(turn, Turn::Tool { .. }) && next_visible_is_tool) {
                lines.push(Line::from(""));
            }
        }
        md.retain_documents(markdown_slot);
        // The wrapped row each logical line starts on, by the exact wrap the
        // render uses; the last entry is the row count. The live tail, a
        // drawer's click target and an approval card's place all follow from it:
        // a long line above shifts them down on screen.
        let mut first_rows = vec![0usize];
        for line in &lines {
            let rows = Paragraph::new(vec![line.clone()])
                .wrap(Wrap { trim: false })
                .line_count(body.width);
            first_rows.push(first_rows[first_rows.len() - 1] + rows);
        }
        let wrapped = first_rows[lines.len()];
        let height = usize::from(body.height);
        let max_back = wrapped.saturating_sub(height);
        if self.scroll_back > 0 {
            if let (Some(previous_wrapped), Some(previous_viewport)) =
                (self.last_wrapped_rows, self.last_viewport_rows)
            {
                let previous_max_back = previous_wrapped.saturating_sub(previous_viewport.into());
                let previous_top = previous_max_back.saturating_sub(self.scroll_back);
                self.scroll_back = max_back.saturating_sub(previous_top);
            }
        }
        self.last_wrapped_rows = Some(wrapped);
        self.last_viewport_rows = Some(body.height);
        self.scroll_back = self.scroll_back.min(max_back);
        // Apply the scroll window and body origin to the wrapped header rows,
        // yielding absolute screen rows for the mouse hit map. Only headers
        // inside the visible wrapped-row window are clickable; the vec is
        // always reassigned so stale entries from a prior frame never linger.
        let top = max_back - self.scroll_back;
        let on_screen = top..top + height;
        self.transcript_rect = body;
        self.transcript_top = top;
        self.drawer_hits = drawer_header_lines
            .into_iter()
            .filter_map(|(target, line)| {
                let row =
                    (first_rows[line]..first_rows[line + 1]).find(|row| on_screen.contains(row))?;
                Some(DrawerHit {
                    target,
                    row: body.y + (row - top) as u16,
                    col_start: body.x,
                    col_end: body.x + body.width,
                })
            })
            .collect();
        if self.search.is_some() || !menu.is_empty() || !mentions.is_empty() {
            // The overlay covers the rows above the composer.
            self.forget_shown_approvals();
        } else {
            self.approvals.drawn(
                approval_lines.into_iter().map(|(id, can_always_allow, l)| {
                    (id, can_always_allow, first_rows[l.start]..first_rows[l.end])
                }),
                on_screen,
                body.width,
            );
        }
        // Only the lines in the window are drawn. Paragraph counts rows in u16,
        // and a long chat has more of them.
        let end = first_rows[..lines.len()].partition_point(|row| *row < top + height);
        let drawn = (first_rows.partition_point(|row| *row <= top) - 1).min(end)..end;
        let scroll = u16::try_from(top - first_rows[drawn.start]).unwrap_or(u16::MAX);
        let lines = &lines[drawn.clone()];
        logical_links.retain_mut(|link| {
            let is_drawn = drawn.contains(&link.line);
            link.line = link.line.saturating_sub(drawn.start);
            is_drawn
        });
        logical_images.retain_mut(|image| {
            let is_drawn = drawn.contains(&image.line);
            image.line = image.line.saturating_sub(drawn.start);
            is_drawn
        });
        self.link_hits = project_link_hits(lines, &logical_links, body, scroll);
        self.image_placements = kitty::project_visible(
            lines,
            &logical_images,
            body,
            scroll,
            body.width,
            body.x.saturating_add(1),
            body.width.saturating_sub(2),
        );
        let transcript = Paragraph::new(lines.to_vec())
            .style(Style::default().bg(theme::SLATE))
            .wrap(Wrap { trim: false });
        frame.render_widget(transcript.scroll((scroll, 0)), body);
        if let Some(row) = self.approvals.marked_row() {
            frame.render_widget(
                Span::styled(g("❯", ">"), Style::default().fg(theme::YELLOW)),
                Rect::new(body.x, body.y + row as u16, 1, 1),
            );
        }
        // Idle and idle-scrolled footers stay blank; while dictation is
        // transcribing the footer carries the cancel hint, and while a turn is
        // running it carries the plain steer/queue/interrupt-and-send key hint
        // (no counters or activity copy; that is the status row's job). The
        // busy hint is withheld while an overlay or dictation owns the keys,
        // since `Ctrl+Enter` / `Esc` then act on that control instead. An
        // approval that is not wholly on screen says so before all of them.
        let approval_out_of_view = self.approvals.out_of_view();
        let footer = if let Some(sign) = &approval_out_of_view {
            sign.as_str()
        } else if self.dictation_transcribing() {
            g(
                "transcribing… · esc cancels",
                "transcribing... - esc cancels",
            )
        } else if self.busy && !self.overlay_active() && !self.dictation_blocks_input() {
            busy_footer_hint(
                !self.input.trim().is_empty(),
                usize::from(transcript_area.width.saturating_sub(2)),
            )
        } else {
            ""
        };
        panel::footer(frame, transcript_area, footer);

        if self.dictation.replaces_composer() {
            self.draw_dictation(frame, composer_area);
            return;
        }
        if let Some(denial) = &self.denial {
            denial.draw(frame, composer_area, denial_waits);
            return;
        }

        // ── composer: highlight bed, accent bar, multi-line, block cursor ────
        let comp = composer_area;
        frame.render_widget(
            Block::default().style(Style::default().bg(theme::BG_HL)),
            comp,
        );
        for k in 0..comp.height {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    g("▎", "|"),
                    Style::default().fg(if self.busy {
                        theme::COMMENT
                    } else {
                        theme::CYAN
                    }),
                ))
                .style(Style::default().bg(theme::BG_HL)),
                Rect::new(comp.x, comp.y + k, 1, 1),
            );
        }
        let input_fg = if self.busy { theme::COMMENT } else { theme::FG };
        let cursor_glyph = g("▏", "_");
        let cursor_style = Style::default().fg(theme::CYAN);

        // Cursor position within input
        let c = self.cursor_byte();
        let cursor_line_idx = self.input[..c].matches('\n').count();
        let line_start = self.input[..c].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let after_cursor_line_end = self.input[c..]
            .find('\n')
            .map(|i| c + i)
            .unwrap_or(self.input.len());

        // Build render lines: cursor line gets before+glyph+after spans
        let mut input_render: Vec<Line> = Vec::new();
        for (li, line_text) in self.input.split('\n').enumerate() {
            if li == cursor_line_idx {
                let before = &self.input[line_start..c];
                let after = &self.input[c..after_cursor_line_end];
                let mut spans: Vec<Span> = Vec::with_capacity(3);
                if !before.is_empty() {
                    spans.push(Span::styled(
                        before.to_string(),
                        Style::default().fg(input_fg),
                    ));
                }
                spans.push(Span::styled(cursor_glyph, cursor_style));
                if !after.is_empty() {
                    spans.push(Span::styled(
                        after.to_string(),
                        Style::default().fg(input_fg),
                    ));
                }
                input_render.push(Line::from(spans));
            } else {
                input_render.push(Line::from(Span::styled(
                    line_text.to_string(),
                    Style::default().fg(input_fg),
                )));
            }
        }
        // Preserve trailing empty line when input ends with '\n'
        if input_render.is_empty() || self.input.ends_with('\n') {
            input_render.push(Line::from(""));
        }

        // Wrap and scroll: keep the cursor's visual row visible, not always bottom.
        let input_w = (comp.width.saturating_sub(2)).max(1) as usize;
        let before_cursor = &self.input[line_start..c];
        let vis_before = UnicodeWidthStr::width(before_cursor);
        // Visual rows occupied by lines before the cursor's logical line
        let prior_rows: u16 = self
            .input
            .split('\n')
            .take(cursor_line_idx)
            .map(|l| {
                let vw = UnicodeWidthStr::width(l).max(1);
                vw.div_ceil(input_w) as u16
            })
            .sum();
        // Cursor's visual row within its own line (0-indexed)
        let cursor_row_in_line = vis_before.checked_div(input_w).unwrap_or(0) as u16;
        let cursor_vis_row = prior_rows + cursor_row_in_line;

        let input_para = Paragraph::new(input_render)
            .style(Style::default().bg(theme::BG_HL))
            .wrap(Wrap { trim: false });
        let wrapped_rows = input_para.line_count(input_w as u16) as u16;
        let max_scroll = wrapped_rows.saturating_sub(comp.height);
        // When cursor is below the visible area, scroll so it's on the last visible row
        let input_scroll = cursor_vis_row
            .saturating_sub(comp.height.saturating_sub(1))
            .min(max_scroll);
        frame.render_widget(
            input_para.scroll((input_scroll, 0)),
            Rect::new(comp.x + 2, comp.y, input_w as u16, comp.height),
        );

        // ── `/` command palette overlay, floated just above the composer ─────
        if !menu.is_empty() {
            self.draw_menu(frame, comp, &menu);
        }
        // ── `@` file-mention picker, floated just above the composer ─────────
        if !mentions.is_empty() {
            self.draw_mentions(frame, comp, &mentions);
        }
        // ── ⌃R history-search overlay, floated just above the composer ───────
        if self.search.is_some() {
            self.draw_search(frame, comp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::action::LoginTarget;
    use ocean_agent_sdk::{AgentSessionId, AgentTurnEvent, AgentTurnId, AgentTurnStatus};
    use serde_json::json;
    use uuid::Uuid;

    /// A chat with the composer pre-filled — avoids the `field_reassign_with_default`
    /// clippy lint that fires on `let mut c = default(); c.input = …`.
    fn chat_with(input: &str) -> ChatComponent {
        ChatComponent {
            input: input.to_string(),
            ..Default::default()
        }
    }
    pub(super) fn render_chat_to_string(
        chat: &mut ChatComponent,
        width: u16,
        height: u16,
    ) -> String {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| chat.draw(frame, frame.area()))
            .expect("draw chat");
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

    fn render_chat_row_colors(
        chat: &mut ChatComponent,
        width: u16,
        height: u16,
        needle: &str,
    ) -> Vec<ratatui::style::Color> {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| chat.draw(frame, frame.area()))
            .expect("draw chat");
        let buf = terminal.backend().buffer();
        for y in buf.area.top()..buf.area.bottom() {
            let row = (buf.area.left()..buf.area.right())
                .filter_map(|x| buf.cell((x, y)))
                .map(|cell| cell.symbol())
                .collect::<String>();
            if row.contains(needle) {
                return (buf.area.left()..buf.area.right())
                    .filter_map(|x| buf.cell((x, y)))
                    .map(|cell| cell.fg)
                    .collect();
            }
        }
        panic!("rendered row did not contain {needle:?}");
    }

    fn extension(extension: &str, payload: serde_json::Value) -> Action {
        Action::AgentEvent(Box::new(AgentTurnEvent::Extension {
            extension: extension.to_string(),
            payload,
            scope: None,
        }))
    }

    /// Nobody typed what starts such a turn, neither now nor in the saved chat.
    #[test]
    fn a_wake_never_looks_like_something_the_person_wrote() {
        use ocean_core::wake::{EVENT, MARKER};
        let why = "Job 3, `make`, ended: exit 0 (after 5 s).";
        let mut live = ChatComponent::default();
        live.update(&extension(EVENT, serde_json::json!({ "why": why })));
        let mut saved = ChatComponent::default();
        let text = format!("[TUI] [workspace: cwd /w]\n{MARKER} {why}\n\nGo on.");
        let row = serde_json::json!({
            "role": "user", "content": [{ "type": "text", "text": text }]
        });
        saved.load_history(crate::shell::sessions::history_from_messages(&[row]));
        for mut chat in [live, saved] {
            assert!(matches!(&chat.turns[..], [Turn::Woken(text)] if text == why));
            let screen = render_chat_to_string(&mut chat, 80, 12);
            assert!(
                screen.contains("Ocean goes on: Job 3, `make`, ended"),
                "{screen}"
            );
        }
    }

    #[test]
    fn dictation_insert_preserves_utf8_cursor_and_neighbor_spacing() {
        let mut chat = chat_with("a你b");
        chat.cursor = Some("a你".len());
        chat.update(&Action::DictationStart {
            id: 7,
            toggle: false,
        });
        chat.update(&Action::DictationStop { id: 7 });
        assert!(chat.dictation_transcribing());
        chat.update(&Action::DictationTranscribed {
            id: 7,
            transcript: Ok("hello world".into()),
        });
        chat.update(&Action::DictationInsert {
            id: 7,
            text: "hello world".into(),
            send: false,
        });
        assert_eq!(chat.input, "a你 hello world b");
        assert_eq!(chat.cursor, Some("a你 hello world ".len()));
        assert!(!chat.dictation_transcribing());
        assert!(chat.can_start_dictation());
        assert!(!chat.busy, "dictation populates but never submits");
        assert!(
            chat.turns.is_empty(),
            "dictation does not create a user turn"
        );
    }

    #[test]
    fn voice_send_submits_an_idle_composer() {
        let mut chat = chat_with("ship");
        chat.update(&Action::DictationStart {
            id: 31,
            toggle: false,
        });
        chat.update(&Action::DictationStop { id: 31 });
        let action = chat.update(&Action::DictationInsert {
            id: 31,
            text: "it".into(),
            send: true,
        });
        assert!(matches!(
            action,
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "ship it"
        ));
        assert!(chat.input.is_empty());
        assert!(chat.busy);
        assert!(chat
            .turns
            .iter()
            .any(|turn| matches!(turn, Turn::User(text) if text == "ship it")));
    }

    #[test]
    fn voice_send_steers_a_busy_turn_like_enter() {
        let mut chat = ChatComponent {
            input: "focus".into(),
            busy: true,
            ..Default::default()
        };
        chat.update(&Action::DictationStart {
            id: 32,
            toggle: false,
        });
        chat.update(&Action::DictationStop { id: 32 });
        let action = chat.update(&Action::DictationInsert {
            id: 32,
            text: "tests".into(),
            send: true,
        });
        assert!(matches!(
            action,
            Some(Action::Steer { text }) if text == "focus tests"
        ));
        assert!(chat.input.is_empty());
        assert!(chat.queued_prompts.is_empty());
        assert!(chat.busy);
    }

    #[test]
    fn voice_send_is_held_back_while_history_search_is_open() {
        let mut chat = chat_with_hist(&["earlier prompt"]);
        chat.input = "draft".into();
        chat.update(&Action::DictationStart {
            id: 33,
            toggle: false,
        });
        chat.update(&Action::DictationStop { id: 33 });
        chat.handle_key(ctrl('r'));
        assert!(chat.search.is_some());
        let action = chat.update(&Action::DictationInsert {
            id: 33,
            text: "spoken".into(),
            send: true,
        });
        assert!(action.is_none());
        assert_eq!(chat.input, "draft spoken");
        assert!(chat.search.is_some());
        assert!(!chat.busy);
        assert!(chat.turns.is_empty());
    }

    #[test]
    fn late_capture_start_cannot_regress_release_to_recording() {
        let mut chat = ChatComponent::default();
        chat.update(&Action::DictationStart {
            id: 4,
            toggle: false,
        });
        chat.update(&Action::DictationStop { id: 4 });
        chat.update(&Action::DictationCaptureStarted { id: 4 });
        assert_eq!(chat.dictation.phase, DictationPhase::Transcribing);
    }

    #[test]
    fn stale_or_cancelled_dictation_cannot_mutate_the_draft() {
        let mut chat = chat_with("keep this");
        chat.update(&Action::DictationStart {
            id: 3,
            toggle: false,
        });
        chat.update(&Action::DictationCancel { id: 3 });
        chat.update(&Action::DictationInsert {
            id: 3,
            text: "stale".into(),
            send: false,
        });
        assert_eq!(chat.input, "keep this");
        assert!(chat.can_start_dictation());
    }

    #[test]
    fn transcribing_footer_shows_hint_and_keeps_composer_visible() {
        let mut chat = chat_with("draft stays editable");
        chat.update(&Action::DictationStart {
            id: 10,
            toggle: true,
        });
        chat.update(&Action::DictationCaptureStarted { id: 10 });
        chat.update(&Action::DictationStop { id: 10 });

        assert!(chat.dictation_transcribing());
        assert!(!chat.dictation_blocks_input());
        assert!(!chat.dictation_is_active());

        let hint = g(
            "transcribing… · esc cancels",
            "transcribing... - esc cancels",
        );
        let screen = render_chat_to_string(&mut chat, 80, 18);
        assert!(screen.contains(hint), "expected footer hint in {screen:?}");
        assert!(
            screen.contains("draft stays editable"),
            "composer stays visible while transcribing: {screen:?}"
        );
        assert!(!screen.contains("TRANSCRIBING"), "{screen:?}");

        chat.update(&Action::DictationInsert {
            id: 10,
            text: "spoken".into(),
            send: false,
        });
        let after = render_chat_to_string(&mut chat, 80, 18);
        assert!(
            !after.contains(hint),
            "footer hint clears after insert: {after:?}"
        );
        assert_eq!(chat.input, "draft stays editable spoken");
    }

    #[test]
    fn live_dictation_replaces_composer_with_real_level_meter() {
        let mut chat = chat_with("draft stays hidden");
        chat.update(&Action::DictationStart {
            id: 9,
            toggle: false,
        });
        chat.update(&Action::DictationCaptureStarted { id: 9 });
        for level in [0.02, 0.2, 0.55, 0.9] {
            chat.update(&Action::DictationLevel { id: 9, level });
        }
        let screen = render_chat_to_string(&mut chat, 72, 18);
        assert!(screen.contains("VOICE"), "{screen:?}");
        assert!(screen.contains("INPUT"), "{screen:?}");
        assert!(screen.contains("release SPACE"), "{screen:?}");
        assert!(!screen.contains("draft stays hidden"), "{screen:?}");
        assert_eq!(chat.input, "draft stays hidden");
    }

    #[test]
    fn dictation_recording_state_reports_elapsed_and_level_only_while_recording() {
        let mut chat = ChatComponent::default();
        assert!(chat.dictation_recording_state().is_none());

        chat.update(&Action::DictationStart {
            id: 11,
            toggle: true,
        });
        assert!(
            chat.dictation_recording_state().is_none(),
            "Starting phase is not yet recording"
        );

        chat.update(&Action::DictationCaptureStarted { id: 11 });
        let (_, initial_level) = chat
            .dictation_recording_state()
            .expect("Recording phase should report state");
        assert_eq!(initial_level, 0.0);

        chat.update(&Action::DictationLevel {
            id: 11,
            level: 0.72,
        });
        let (_, level) = chat
            .dictation_recording_state()
            .expect("Recording phase should report latest level");
        assert!((level - 0.72).abs() < 1e-6, "level={level}");

        chat.update(&Action::DictationLevel { id: 11, level: 1.5 });
        let (_, clamped) = chat
            .dictation_recording_state()
            .expect("Recording phase should clamp level");
        assert_eq!(clamped, 1.0);

        chat.update(&Action::DictationStop { id: 11 });
        assert!(
            chat.dictation_recording_state().is_none(),
            "Transcribing phase clears recording state"
        );

        chat.update(&Action::DictationCancel { id: 11 });
        assert!(chat.dictation_recording_state().is_none());
    }

    #[test]
    fn draw_dictation_shows_yellow_cap_warning_within_ten_seconds() {
        let mut chat = ChatComponent::default();
        chat.update(&Action::DictationStart {
            id: 12,
            toggle: false,
        });
        chat.update(&Action::DictationCaptureStarted { id: 12 });
        chat.update(&Action::DictationLevel { id: 12, level: 0.4 });
        chat.dictation.started_at = Some(Instant::now());

        let render = |chat: &ChatComponent, max_secs: u64| -> (String, Color) {
            let backend = ratatui::backend::TestBackend::new(72, 4);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| {
                    chat.draw_dictation_with_max_secs(frame, Rect::new(0, 0, 72, 4), max_secs);
                })
                .unwrap();
            let buf = terminal.backend().buffer();
            let mut header = String::new();
            let mut voice_fg = Color::Reset;
            for x in 0..72 {
                let cell = &buf[(x, 0)];
                header.push_str(cell.symbol());
                if cell.symbol() == "V" && voice_fg == Color::Reset {
                    voice_fg = cell.fg;
                }
            }
            (header, voice_fg)
        };

        let (normal_header, normal_fg) = render(&chat, 300);
        assert!(normal_header.contains("VOICE"), "{normal_header:?}");
        assert!(!normal_header.contains("left"), "{normal_header:?}");
        assert_eq!(normal_fg, theme::CYAN);

        let (warn_header, warn_fg) = render(&chat, 8);
        assert!(warn_header.contains("VOICE"), "{warn_header:?}");
        assert!(warn_header.contains("s left"), "{warn_header:?}");
        assert_eq!(warn_fg, theme::YELLOW);
    }

    #[test]
    fn component_render_replaces_and_unmounts_by_id() {
        let mut chat = ChatComponent::default();
        let sid = AgentSessionId(Uuid::new_v4());
        chat.update(&Action::AgentEvent(Box::new(
            AgentTurnEvent::ComponentRender {
                session_id: sid,
                component_id: "health".into(),
                kind: "progress".into(),
                props: json!({ "label": "build", "value": 0.25, "max": 1.0 }),
                replace: false,
            },
        )));
        chat.update(&Action::AgentEvent(Box::new(
            AgentTurnEvent::ComponentRender {
                session_id: sid,
                component_id: "health".into(),
                kind: "progress".into(),
                props: json!({ "label": "build", "value": 1.0, "max": 1.0 }),
                replace: true,
            },
        )));
        assert_eq!(
            chat.turns
                .iter()
                .filter(|t| matches!(t, Turn::Component { .. }))
                .count(),
            1
        );
        chat.update(&Action::AgentEvent(Box::new(
            AgentTurnEvent::ComponentUnmount {
                session_id: sid,
                component_id: "health".into(),
            },
        )));
        assert!(!chat
            .turns
            .iter()
            .any(|t| matches!(t, Turn::Component { .. })));
    }

    #[test]
    fn component_replace_moves_id_between_inline_and_pinned_without_duplicates() {
        let mut chat = ChatComponent::default();
        let sid = AgentSessionId(Uuid::new_v4());
        let render = |pinned| {
            Action::AgentEvent(Box::new(AgentTurnEvent::ComponentRender {
                session_id: sid,
                component_id: "health".into(),
                kind: "stat".into(),
                props: json!({ "title": "health", "pinned": pinned }),
                replace: true,
            }))
        };

        chat.update(&render(false));
        chat.update(&render(true));
        assert!(chat.pinned.is_some());
        assert!(!chat
            .turns
            .iter()
            .any(|turn| matches!(turn, Turn::Component { id, .. } if id == "health")));

        chat.update(&render(false));
        assert!(chat.pinned.is_none());
        assert_eq!(
            chat.turns
                .iter()
                .filter(|turn| matches!(turn, Turn::Component { id, .. } if id == "health"))
                .count(),
            1
        );
    }

    #[test]
    fn new_session_and_history_load_clear_pinned_components() {
        let mut chat = ChatComponent {
            pinned: Some(Turn::Component {
                id: "pin".into(),
                kind: "stat".into(),
                props: json!({}),
                resolved: None,
            }),
            ..Default::default()
        };
        chat.run_slash("/new", "");
        assert!(chat.pinned.is_none());

        chat.pinned = Some(Turn::Component {
            id: "pin".into(),
            kind: "stat".into(),
            props: json!({}),
            resolved: None,
        });
        chat.load_history(Vec::new());
        assert!(chat.pinned.is_none());
    }

    #[test]
    fn chart_projection_is_compact_and_terminal_safe() {
        let lines = component_lines(
            "chart",
            &json!({ "title": "load\ttrend", "series": [{"value": 1}, {"value": 4}] }),
            40,
            None,
        );
        assert!(lines.len() >= 3);
        assert!(lines.iter().any(|line| line.to_string().contains('█')));
        assert!(!lines.iter().any(|line| line.to_string().contains('\t')));

        let hostile = component_lines(
            "gallery",
            &json!({ "title": "x\u{1b}[31m", "images": [{"caption": "a\tb", "src": "x\r.png"}] }),
            30,
            None,
        );
        assert!(hostile.iter().all(|line| {
            let text = line.to_string();
            !text.contains('\u{1b}') && !text.contains('\t') && !text.contains('\r')
        }));
    }

    /// `clients/tui.md` in ocean-core tells the agent which kinds are drawn.
    #[test]
    fn the_agent_is_told_which_components_the_terminal_draws() {
        let text = ocean_core::clients::client(Some("tui")).text;
        let (_, components) = text.rsplit_once("\n\n").unwrap();
        for kind in [
            "kanban",
            "form",
            "table",
            "progress",
            "markdown",
            "dashboard",
            "chart",
            "interactive_plot",
            "timeline",
            "stat",
            "file_tree",
            "diff",
            "code",
            "callout",
            "gallery",
            "confirm",
            "map",
            "video",
            "deck",
            "choice",
        ] {
            let sentence = components.split(". ").find(|told| told.contains(kind));
            let card = component_lines(kind, &json!({}), 60, None);
            assert_eq!(
                sentence.unwrap().contains("shows only its name"),
                card.iter()
                    .any(|line| line.to_string().contains("web-only")),
                "{kind}"
            );
        }
    }

    #[test]
    fn advisor_extension_appends_advisor_turn() {
        let mut chat = ChatComponent::default();
        chat.update(&extension(
            "advisor",
            json!({ "note": "consider a smaller diff", "severity": "concern", "model": "opus" }),
        ));
        assert_eq!(chat.turns.len(), 1);
        match &chat.turns[0] {
            Turn::Advisor {
                note,
                severity,
                model,
            } => {
                assert_eq!(note, "consider a smaller diff");
                assert_eq!(severity, "concern");
                assert_eq!(model, "opus");
            }
            _ => panic!("expected an advisor turn"),
        }
    }

    #[test]
    fn advisor_defaults_missing_fields() {
        let mut chat = ChatComponent::default();
        chat.update(&extension("advisor", json!({ "note": "heads up" })));
        assert_eq!(chat.turns.len(), 1);
        match &chat.turns[0] {
            Turn::Advisor {
                severity, model, ..
            } => {
                assert_eq!(severity, "info");
                assert_eq!(model, "");
            }
            _ => panic!("expected an advisor turn"),
        }
    }

    #[test]
    fn a_chat_that_stays_on_the_owners_computers_says_so_once() {
        let mut chat = ChatComponent::default();
        let text = "This chat stays on your own computers.";
        chat.update(&extension("ocean.local_only", json!({ "text": text })));
        assert!(matches!(&chat.turns[..], [Turn::Notice(told)] if told == text));
        // What a later Ocean may send without words.
        chat.update(&extension("ocean.local_only", json!({})));
        assert_eq!(chat.turns.len(), 1);
    }

    #[test]
    fn empty_note_is_skipped() {
        let mut chat = ChatComponent::default();
        chat.update(&extension(
            "advisor",
            json!({ "note": "   ", "severity": "info" }),
        ));
        chat.update(&extension("advisor", json!({ "severity": "blocker" })));
        assert!(chat.turns.is_empty());
    }

    fn perm_envelope(pid: PermissionId, event: OceanEvent) -> Action {
        Action::OceanEvent(Box::new(ocean_core::EventEnvelope {
            id: ocean_core::EventId::new_v4(),
            at: chrono::Utc::now(),
            session_id: None,
            request_id: Some(ocean_core::RequestId::new_v4()),
            permission_id: Some(pid),
            origin: None,
            event,
        }))
    }

    fn asks(id: PermissionId, args: serde_json::Value) -> Action {
        asks_to_use("land_pr", id, args, false)
    }

    fn asks_to_use(
        tool: &str,
        id: PermissionId,
        args: serde_json::Value,
        can_always_allow: bool,
    ) -> Action {
        perm_envelope(
            id,
            OceanEvent::PermissionRequest {
                tool: tool.into(),
                reason: format!("permission required for {tool}"),
                args,
                person_required: false,
                can_always_allow,
            },
        )
    }

    fn decided(action: Option<Action>) -> Option<(PermissionId, PermissionDecision)> {
        match action {
            Some(Action::PermissionDecided {
                permission_id,
                decision,
                by_person: true,
            }) => Some((permission_id, decision)),
            None | Some(Action::Status(_)) => None,
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Press ⌃Y, or ⌃N and Enter, and return the card it answered, if it answered
    /// one.
    fn press(chat: &mut ChatComponent, letter: char) -> Option<PermissionId> {
        let mut action = chat.handle_key(ctrl(letter));
        if letter == 'n' {
            assert!(action.is_none(), "a no can have a reason: {action:?}");
            if chat.denial.is_some() {
                action = chat.handle_key(key(KeyCode::Enter));
            }
        }
        let (permission_id, decision) = decided(action)?;
        let expected = match letter {
            'y' => PermissionDecision::Allow,
            _ => PermissionDecision::Deny { reason: None },
        };
        assert_eq!(decision, expected);
        Some(permission_id)
    }

    /// Draw the chat, and let the time pass that it takes to read a card.
    fn read(chat: &mut ChatComponent, width: u16, height: u16) -> String {
        let screen = render_chat_to_string(chat, width, height);
        chat.reading_time_passes();
        screen
    }

    /// The text beside the bar of every approval card on screen, one per row.
    fn card_text(screen: &str) -> Vec<String> {
        screen
            .lines()
            .filter_map(|row| Some(row.split_once("  ▎ ")?.1.trim_end().to_owned()))
            .collect()
    }

    #[test]
    fn permission_request_then_decision_resolves_card() {
        let mut chat = ChatComponent::default();
        let pid = PermissionId::new_v4();
        chat.update(&asks(pid, json!({})));
        assert_eq!(chat.waiting_permissions(), [pid], "card should be pending");
        // ⌃Y targets the pending card.
        read(&mut chat, 80, 24);
        assert_eq!(press(&mut chat, 'y'), Some(pid));
        // The daemon's decision event resolves it.
        chat.update(&perm_envelope(
            pid,
            OceanEvent::PermissionDecision {
                allowed: true,
                reason: None,
                device: None,
            },
        ));
        assert!(
            chat.waiting_permissions().is_empty(),
            "card should be resolved"
        );
    }

    #[test]
    fn a_settled_card_says_which_device_answered() {
        for (allowed, reason, device, line) in [
            (true, None, None, "allowed: land_pr"),
            (
                true,
                None,
                Some("Ana's phone"),
                "allowed from Ana's phone: land_pr",
            ),
            (
                true,
                Some("allow_session"),
                Some("Ana's phone"),
                "always allowed from Ana's phone: land_pr",
            ),
            (
                false,
                Some("no"),
                Some("Ana's phone"),
                "denied from Ana's phone: land_pr",
            ),
        ] {
            let mut chat = ChatComponent::default();
            let pid = PermissionId::new_v4();
            chat.update(&asks(pid, json!({})));
            chat.update(&perm_envelope(
                pid,
                OceanEvent::PermissionDecision {
                    allowed,
                    reason: reason.map(str::to_string),
                    device: device.map(str::to_string),
                },
            ));
            let screen = render_chat_to_string(&mut chat, 80, 24);
            assert!(screen.contains(line), "{line}: {screen}");
        }
    }

    #[test]
    fn an_approval_card_shows_every_field_live_and_after_a_reconnect() {
        let long = "0123456789".repeat(12);
        let args = json!({"number": 7, "reason": "all\ngreen", "zeal": long});
        let status = ocean_core::PermissionStatus {
            permission_id: PermissionId::new_v4(),
            request_id: RequestId::new_v4(),
            session_id: None,
            tool: "land_pr".into(),
            reason: "permission required for land_pr".into(),
            args: args.clone(),
            created_at: chrono::Utc::now(),
            person_required: true,
            can_always_allow: false,
            room: None,
        };
        for action in [
            asks(PermissionId::new_v4(), args),
            Action::PendingPermissions(vec![status]),
        ] {
            let mut chat = ChatComponent::default();
            chat.update(&action);
            let text = card_text(&render_chat_to_string(&mut chat, 60, 24));
            assert_eq!(text[..2], ["permission required for land_pr", "number: 7"]);
            assert_eq!(text[text.len() - 2..], ["The agent says: all", "  green"]);
            let value: String = text[2..text.len() - 2].iter().map(|t| t.trim()).collect();
            assert_eq!(value, format!("zeal: {long}"));
        }
    }

    #[test]
    fn ctrl_y_and_ctrl_n_scroll_to_a_card_that_is_off_screen() {
        for letter in ['y', 'n'] {
            let mut chat = ChatComponent::default();
            for index in 0..40 {
                chat.turns.push(Turn::User(format!("row {index}")));
            }
            let pid = PermissionId::new_v4();
            render_chat_to_string(&mut chat, 60, 16);
            chat.update(&asks(pid, json!({"number": 7})));
            assert_eq!(press(&mut chat, letter), None, "no frame has shown it yet");

            chat.scroll_back = 30;
            let screen = render_chat_to_string(&mut chat, 60, 16);
            assert!(card_text(&screen).is_empty(), "premise: it is off screen");
            assert!(screen.contains("approval: 4 more lines below"), "{screen}");
            assert_eq!(press(&mut chat, letter), None);

            let screen = read(&mut chat, 60, 16);
            assert!(screen.contains("number: 7"), "{screen}");
            assert!(!screen.contains("approval: "), "{screen}");
            assert_eq!(press(&mut chat, letter), Some(pid));
        }
    }

    /// Nobody allows what they did not see, neither once nor for the run.
    #[test]
    fn a_long_command_is_allowed_only_after_all_of_it_was_shown() {
        let steps: Vec<String> = (0..60).map(|step| format!("step {step}.")).collect();
        let args = json!({"command": steps.join("\n"), "reason": "quick"});
        for letter in ['y', 'r'] {
            let mut chat = ChatComponent::default();
            let pid = PermissionId::new_v4();
            chat.update(&asks_to_use("bash", pid, args.clone(), true));
            let mut shown = read(&mut chat, 60, 16);
            assert!(shown.contains("The agent says: quick"), "{shown}");
            assert!(!shown.contains("approval needed"), "{shown}");
            assert!(shown.contains("more lines above"), "{shown}");

            let mut presses = 0;
            let decision = loop {
                if let Some(decided) = decided(chat.handle_key(ctrl(letter))) {
                    break decided.1;
                }
                shown.push_str(&read(&mut chat, 60, 16));
                presses += 1;
                assert!(presses < 20, "the card can be read to its end");
            };
            assert!(presses > 1, "premise: it does not fit on one screen");
            assert!(shown.contains("approval needed: bash"));
            for step in &steps {
                assert!(shown.contains(step), "{step} was never on screen");
            }
            let expected = match letter {
                'y' => PermissionDecision::Allow,
                _ => PermissionDecision::AllowSession,
            };
            assert_eq!(decision, expected);

            // A new width cuts the rows anew, so they have to be read again.
            read(&mut chat, 50, 16);
            assert_eq!(press(&mut chat, 'y'), None);
            // No is always taken.
            assert_eq!(press(&mut chat, 'n'), Some(pid));
        }
    }

    #[test]
    fn a_card_says_what_the_call_does_and_offers_its_answers() {
        let mut chat = ChatComponent::default();
        let command = json!({"command": "cargo test"});
        let question = asks_to_use("bash", PermissionId::new_v4(), command, true);
        let Action::OceanEvent(event) = &question else {
            unreachable!()
        };
        let turn = event.request_id.unwrap();
        chat.turn_folders.insert(turn, "~/dev/app".into());
        chat.update(&question);
        let screen = render_chat_to_string(&mut chat, 100, 24);
        assert_eq!(
            card_text(&screen),
            ["Run in ~/dev/app", "command: cargo test"]
        );
        let all = "⌃Y Allow once · ⌃R Allow every bash call until this run ends · ⌃N Deny";
        assert!(screen.contains(all), "{screen}");
        // Each answer has its own row where they do not fit on one.
        let screen = render_chat_to_string(&mut chat, 60, 24);
        let row = "    ⌃R Allow every bash call until this run ends";
        let mut rows = screen.lines().map(|row| row.trim_end_matches([' ', '│']));
        assert!(rows.any(|line| line.ends_with(row)), "{screen}");

        let mut chat = ChatComponent::default();
        let edit = json!({"path": "a.rs", "old_string": "one", "new_string": "two"});
        chat.update(&asks_to_use("edit", PermissionId::new_v4(), edit, false));
        let screen = render_chat_to_string(&mut chat, 100, 24);
        assert_eq!(
            card_text(&screen),
            ["Change a.rs, +1 −1", "path: a.rs", "- one", "+ two"]
        );
        assert!(screen.contains("⌃Y Allow once · ⌃N Deny"), "{screen}");
    }

    #[test]
    fn ctrl_r_allows_for_the_run_only_where_that_counts() {
        let mut chat = ChatComponent::default();
        let pid = PermissionId::new_v4();
        chat.update(&asks(pid, json!({})));
        read(&mut chat, 80, 24);
        let answer = chat.handle_key(ctrl('r'));
        assert!(
            matches!(&answer, Some(Action::Status(said)) if said.contains("only be allowed once")),
            "{answer:?}"
        );
        assert!(chat.search.is_none(), "the key is about the question");

        assert_eq!(press(&mut chat, 'n'), Some(pid));
        chat.resolve_permission(pid, false, "denied".into());
        chat.handle_key(ctrl('r'));
        assert!(chat.search.is_some());
    }

    #[test]
    fn a_no_can_carry_a_sentence_and_leaves_the_draft_alone() {
        let mut chat = chat_with("my draft");
        let pid = PermissionId::new_v4();
        chat.update(&asks(pid, json!({})));
        render_chat_to_string(&mut chat, 80, 24);
        assert!(chat.handle_key(ctrl('n')).is_none());
        let screen = render_chat_to_string(&mut chat, 80, 24);
        assert!(
            screen.contains("Deny land_pr: tell the agent why"),
            "{screen}"
        );
        type_chars(&mut chat, "/use  the oldd");
        chat.handle_key(key(KeyCode::Backspace));
        chat.handle_event(&crossterm::event::Event::Paste("\nbranch y".into()));
        let screen = render_chat_to_string(&mut chat, 80, 24);
        assert!(screen.contains("/use  the old branch y▏"), "{screen}");
        assert!(!screen.contains("my draft"), "{screen}");
        assert!(chat.wants_tab() && !chat.can_start_dictation());

        // Back leaves the question open.
        assert!(chat.handle_key(key(KeyCode::Esc)).is_none());
        assert_eq!(chat.waiting_permissions(), [pid]);
        chat.handle_key(ctrl('n'));
        type_chars(&mut chat, " not now ");
        let reason = Some("not now".to_owned());
        assert_eq!(
            decided(chat.handle_key(key(KeyCode::Enter))),
            Some((pid, PermissionDecision::Deny { reason }))
        );
        assert_eq!(chat.input, "my draft");
    }

    /// What somebody types when the question is answered elsewhere must not land
    /// in the composer, nor answer anything.
    #[test]
    fn a_no_for_a_question_that_was_answered_elsewhere_is_not_sent() {
        for typed in ["", "becau"] {
            let mut chat = ChatComponent::default();
            let pid = PermissionId::new_v4();
            chat.update(&asks(pid, json!({})));
            render_chat_to_string(&mut chat, 80, 24);
            chat.handle_key(ctrl('n'));
            type_chars(&mut chat, typed);
            chat.resolve_permission(pid, true, "allowed".into());
            let screen = render_chat_to_string(&mut chat, 80, 24);
            let still_there = !typed.is_empty();
            assert_eq!(screen.contains("was answered already"), still_there);
            type_chars(&mut chat, "se");
            if still_there {
                assert!(chat.handle_key(key(KeyCode::Enter)).is_none());
                assert!(chat.denial.is_none());
            }
            assert_eq!(chat.input, if still_there { "" } else { "se" });
        }
    }

    /// Most terminals send a key that is held down as a run of presses.
    #[test]
    fn a_held_key_does_not_allow_a_call() {
        let mut chat = ChatComponent::default();
        let pid = PermissionId::new_v4();
        chat.update(&asks(pid, json!({"number": 7})));
        for _ in 0..3 {
            render_chat_to_string(&mut chat, 60, 24);
            assert_eq!(press(&mut chat, 'y'), None);
        }
        chat.reading_time_passes();
        render_chat_to_string(&mut chat, 60, 24);
        assert_eq!(press(&mut chat, 'y'), Some(pid));
    }

    #[test]
    fn with_two_approvals_the_keys_answer_the_marked_one() {
        let mut chat = ChatComponent::default();
        let (first, second) = (PermissionId::new_v4(), PermissionId::new_v4());
        let marked = |screen: &str| {
            let mut rows = screen.lines();
            rows.find(|row| row.contains("❯ ⚠ approval needed: land_pr"))?;
            Some(rows.nth(1)?.trim().to_owned())
        };
        chat.update(&asks(first, json!({"number": 1})));
        let screen = render_chat_to_string(&mut chat, 60, 24);
        assert_eq!(marked(&screen), None, "one card needs no mark: {screen}");
        chat.update(&asks(second, json!({"number": 2})));

        let screen = read(&mut chat, 60, 24);
        assert_eq!(marked(&screen).as_deref(), Some("▎ number: 1"), "{screen}");
        assert_eq!(press(&mut chat, 'y'), Some(first));

        // Only the second one is on screen now.
        for index in 0..5 {
            chat.turns.insert(1, Turn::User(format!("row {index}")));
        }
        let screen = read(&mut chat, 60, 14);
        assert!(!screen.contains("number: 1"), "{screen}");
        assert_eq!(marked(&screen).as_deref(), Some("▎ number: 2"), "{screen}");
        assert_eq!(press(&mut chat, 'y'), Some(second));

        // A press meant for a card that has just settled answers nothing.
        read(&mut chat, 60, 40);
        chat.resolve_permission(first, false, "denied".into());
        assert_eq!(press(&mut chat, 'y'), None);
        read(&mut chat, 60, 40);
        assert_eq!(press(&mut chat, 'y'), Some(second));
    }

    #[test]
    fn ctrl_y_does_not_answer_a_card_behind_a_list() {
        let mut chat = chat_with("/");
        let pid = PermissionId::new_v4();
        chat.update(&asks(pid, json!({"number": 7})));
        read(&mut chat, 80, 24);
        assert_eq!(press(&mut chat, 'y'), None);

        chat.input.clear();
        read(&mut chat, 80, 24);
        assert_eq!(press(&mut chat, 'y'), Some(pid));
    }

    #[test]
    fn each_device_change_is_one_line() {
        let mut chat = ChatComponent::default();
        for (what, line) in [
            (
                DeviceChangeKind::Waiting,
                "A device asks to connect: iPhone, signed in as ana_b@example.com. Answer it with \
                 /connect",
            ),
            (
                DeviceChangeKind::Connected,
                "Device connected: iPhone, signed in as ana_b@example.com",
            ),
            (
                DeviceChangeKind::Removed,
                "Device removed: iPhone, signed in as ana_b@example.com",
            ),
        ] {
            let before = chat.turns.len();
            chat.update(&Action::OceanEvent(Box::new(
                ocean_core::EventEnvelope::new(OceanEvent::DeviceChange {
                    what,
                    name: "iPho\nne".into(),
                    sign_in: "ana_b@example.com".into(),
                }),
            )));
            assert_eq!(chat.turns.len(), before + 1);
            assert!(matches!(chat.turns.last(), Some(Turn::Notice(text)) if text == line));
        }
    }

    #[test]
    fn ctrl_o_toggles_tool_expansion() {
        let mut chat = ChatComponent::default();
        assert!(!chat.tools_expanded);
        chat.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
        assert!(chat.tools_expanded);
        chat.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
        assert!(!chat.tools_expanded);
    }

    #[test]
    fn truncate_to_width_preserves_fitting_text_and_bounds_clipped_text() {
        let ellipsis = g("…", "...");
        let ellipsis_width = UnicodeWidthStr::width(ellipsis);
        for input in ["abcdefghij", "漢字漢字漢字", "🙂🙂🙂🙂🙂"] {
            let width = UnicodeWidthStr::width(input);
            assert_eq!(truncate_to_width(input, 0), "");
            assert_eq!(truncate_to_width(input, width), input);
            assert_eq!(truncate_to_width(input, width + 1), input);

            for max_width in ellipsis_width..width {
                let clipped = truncate_to_width(input, max_width);
                assert!(
                    UnicodeWidthStr::width(clipped.as_str()) <= max_width,
                    "{input:?} clipped to {clipped:?} exceeds {max_width} cells"
                );
                assert!(
                    clipped.ends_with(ellipsis),
                    "{clipped:?} lacks {ellipsis:?}"
                );
            }
            assert_eq!(truncate_to_width(input, ellipsis_width), ellipsis);
        }
    }

    #[test]
    fn truncate_to_width_hard_cuts_when_ellipsis_does_not_fit() {
        let ellipsis_width = UnicodeWidthStr::width(g("…", "..."));
        let input = "abcdefghij";
        for max_width in 0..ellipsis_width {
            assert_eq!(truncate_to_width(input, max_width), &input[..max_width]);
        }
    }

    #[test]
    fn pad_to_width_expands_tabs_and_pads_to_exact_cell_width() {
        let ellipsis = g("…", "...");
        let clipped_width = UnicodeWidthStr::width(ellipsis) + 1;
        let clipped_and_padded = format!("{ellipsis} ");
        for (input, width, expected) in [
            ("a\t漢🙂", 11, "a    漢🙂  "),
            ("漢字漢字", clipped_width, clipped_and_padded.as_str()),
            ("漢", 0, ""),
        ] {
            let padded = pad_to_width(input, width);
            assert_eq!(UnicodeWidthStr::width(padded.as_str()), width);
            assert_eq!(padded, expected);
        }
    }

    #[test]
    fn flatten_oneline_collapses_whitespace_and_drops_controls() {
        assert_eq!(
            flatten_oneline("  first\t\r\n  sec\x1bond\u{2003}third\x07  "),
            "first second third"
        );
    }

    #[test]
    fn dictation_level_glyph_clamps_to_lowest_and_highest_glyphs() {
        for level in [0.0, -1.0] {
            assert_eq!(dictation_level_glyph(level), g("▁", "."));
        }
        for level in [1.0, 2.0] {
            assert_eq!(dictation_level_glyph(level), g("█", "@"));
        }
    }

    #[test]
    fn a_typed_message_keeps_its_lines() {
        let mut chat = ChatComponent::default();
        chat.turns.push(Turn::User("fix this:\n\n\tpanic".into()));
        chat.turns.push(Turn::Steer {
            steer_id: "1".into(),
            text: "first the test\nthen the code".into(),
            pending: true,
        });
        chat.turns.push(Turn::Queued("commit it\npush it".into()));
        let screen = render_chat_to_string(&mut chat, 60, 20);
        let rows: Vec<&str> = screen.lines().map(str::trim).collect();
        for shown in [
            &["❯ fix this:", "", "panic"][..],
            &["↳ steering: first the test", "then the code  · pending"],
            &["◌ commit it", "push it  · queued"],
        ] {
            let found = rows.windows(shown.len()).any(|rows| rows == shown);
            assert!(found, "{shown:?}\n{screen}");
        }
    }

    #[test]
    fn sanitize_line_expands_tabs_and_drops_controls() {
        // Raw tabs make the terminal jump to ITS tab stops while ratatui
        // paints at its own cell math — the smeared-bleed bug John hit with
        // the read tool's `<lineno>\t<code>` output lines.
        assert_eq!(sanitize_line("1108\t}"), "1108    }");
        // ESC/CR and friends drop; plain text passes through untouched.
        assert_eq!(sanitize_line("a\x1b[31mred\r\tb"), "a[31mred    b");
        assert_eq!(sanitize_line("plain text"), "plain text");
    }

    #[test]
    fn clamp_line_truncates_but_preserves_whitespace() {
        // Unlike one_line, indentation must survive — it's signal in tool
        // output previews.
        assert_eq!(clamp_line("  indented ok", 40), "  indented ok");
        // A giant single line hard-stops at max chars (one screen row), with
        // an ellipsis marking the cut.
        let blob = "x".repeat(500);
        let clamped = clamp_line(&blob, 40);
        assert_eq!(clamped.chars().count(), 40);
        assert!(clamped.ends_with('…'));
    }

    #[test]
    fn humanize_preview_picks_salient_arg_and_flattens_to_one_line() {
        // bash → the command, whitespace flattened so it can't wrap a header.
        let bash = humanize_preview(
            "bash",
            &json!({ "command": "echo hi\nrm x", "cwd": "/tmp" }),
        );
        assert!(!bash.contains('\n'), "preview must be one line");
        assert!(bash.contains("echo hi"));
        assert!(bash.contains("rm x"));
        // grep → pattern + path joined; write → path only, NEVER content.
        assert_eq!(
            humanize_preview("grep", &json!({ "pattern": "TODO", "path": "/src" })),
            "TODO /src"
        );
        let write = humanize_preview("write", &json!({ "path": "/a.txt", "content": "secret" }));
        assert_eq!(write, "/a.txt");
        assert!(
            !write.contains("secret"),
            "header must not echo file content"
        );
        // Pathless write/edit: NEVER fall through to the scalar fallback —
        // that would print `content: <payload>` into the collapsed header.
        let pathless = humanize_preview("write", &json!({ "content": "secret" }));
        assert!(
            !pathless.contains("secret"),
            "pathless write must not echo content: {pathless}"
        );
        assert!(pathless.is_empty(), "pathless write previews as empty");
        // Unknown/MCP tool with scalar args → readable `key: value` fallback.
        let unk = humanize_preview("mcp_foo", &json!({ "foo": 1, "bar": "baz" }));
        assert!(unk.contains("foo: 1"), "scalar fallback: {unk}");
        assert!(unk.contains("bar: baz"), "string fallback: {unk}");
    }

    fn project_compat_command_catalog() -> ocean_agent_sdk::ProjectCommandCatalog {
        ocean_agent_sdk::ProjectCommandCatalog {
            root: "/workspace/a".into(),
            commands: vec![ocean_agent_sdk::ProjectCommandEntry {
                name: "/review".into(),
                source: "Claude .claude/commands/review.md".into(),
                description: "Review changes".into(),
            }],
            diagnostics: Vec::new(),
        }
    }

    #[test]
    fn project_compat_command_palette_to_intent_and_arguments() {
        for (input, expected) in [
            ("/review", ""),
            ("/review a  b $ARGUMENTS", "a  b $ARGUMENTS"),
            ("/review  a  b  ", " a  b  "),
        ] {
            let mut chat = chat_with(input);
            chat.set_project_commands(project_compat_command_catalog());
            if expected.is_empty() {
                let matches = chat.slash_matches();
                assert_eq!(matches[0].name, "/review");
                assert!(matches[0]
                    .desc
                    .contains("Claude .claude/commands/review.md"));
            }
            let action = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            let Some(Action::SubmitProjectCommand {
                intent,
                prompt,
                submission_id,
            }) = action
            else {
                panic!("expected command intent");
            };
            assert_eq!(intent.name, "/review");
            assert_eq!(intent.root, "/workspace/a");
            assert_eq!(intent.arguments, expected);
            assert_eq!(prompt, input);
            assert!(chat.has_pending_submission(submission_id));
            assert!(chat.is_busy());
        }
    }

    #[test]
    fn project_compat_command_native_precedence_and_catalog_clear() {
        assert_eq!(
            slash::COMMANDS.iter().map(|c| c.name).collect::<Vec<_>>(),
            ocean_agent_sdk::NATIVE_SLASH_NAMES
        );
        let mut chat = chat_with("/new");
        let mut catalog = project_compat_command_catalog();
        catalog.commands[0].name = "/new".into();
        chat.set_project_commands(catalog);
        assert_eq!(
            chat.slash_matches()
                .iter()
                .filter(|c| c.name == "/new")
                .count(),
            1
        );
        assert!(matches!(
            chat.run_slash("/new", ""),
            Some(Action::RequestNewSession { .. })
        ));
        chat.set_project_commands(project_compat_command_catalog());
        chat.set_project_commands(Default::default());
        chat.input = "/review".into();
        assert!(chat.slash_matches().is_empty());
        assert!(matches!(
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Action::Status(_))
        ));
    }

    #[test]
    fn project_compat_command_exact_foreign_name_beats_native_prefix_match() {
        let mut chat = chat_with("/mo");
        let mut catalog = project_compat_command_catalog();
        catalog.commands[0].name = "/mo".into();
        chat.set_project_commands(catalog);
        assert_eq!(chat.slash_matches()[0].name, "/mo");
        assert!(
            matches!(chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), Some(Action::SubmitProjectCommand { intent, .. }) if intent.name == "/mo")
        );
    }

    #[test]
    fn project_compat_command_rejection_never_queues_raw_slash_text() {
        for busy in [false, true] {
            let mut chat = chat_with("/review x");
            chat.set_project_commands(project_compat_command_catalog());
            let Some(Action::SubmitProjectCommand {
                submission_id,
                prompt,
                ..
            }) = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            else {
                panic!("command");
            };
            chat.update(&Action::InterruptTurn);
            let action = if busy {
                Action::TurnSessionBusy {
                    submission_id,
                    prompt,
                    session_id: AgentSessionId(Uuid::from_u128(532)),
                    binding_generation: 0,
                }
            } else {
                chat.queued_prompts_model_generation = Some(1);
                Action::TurnSendFailed {
                    submission_id,
                    prompt,
                    err: "rejected".into(),
                }
            };
            chat.update(&action);
            assert_eq!(chat.busy, busy);
            assert_eq!(
                chat.queued_prompts_pause_owner,
                if busy {
                    QueuePauseOwner::Interrupt
                } else {
                    QueuePauseOwner::None
                }
            );
            assert!(chat.queued_prompts.is_empty());
            assert_eq!(chat.input, "/review x");
        }
    }

    #[test]
    fn project_compat_command_rejection_after_interrupt_preserves_only_model_barrier() {
        for pending_model in [false, true] {
            let mut chat = chat_with("/review x");
            chat.set_project_commands(project_compat_command_catalog());
            let Some(Action::SubmitProjectCommand {
                submission_id,
                prompt,
                ..
            }) = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            else {
                panic!("command");
            };
            let generation = pending_model.then(|| chat.pause_queued_prompts_for_model());
            chat.update(&Action::InterruptTurn);
            assert_eq!(chat.queued_prompts_pause_owner, QueuePauseOwner::Interrupt);
            chat.update(&Action::TurnSendFailed {
                submission_id,
                prompt,
                err: "project trust revoked".into(),
            });
            assert!(!chat.busy);
            assert_eq!(chat.queued_prompts_pause_owner, QueuePauseOwner::None);
            assert_eq!(chat.queued_prompts_model_generation, generation);
            assert_eq!(chat.queued_prompts_paused, pending_model);
            assert!(chat.queued_prompts.is_empty());
            assert_eq!(chat.input, "/review x");
            if let Some(generation) = generation {
                assert!(chat.release_model_queued_prompt(generation).is_none());
            }
            assert!(matches!(
                chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Some(Action::SubmitProjectCommand { .. })
            ));
        }
    }

    #[test]
    fn project_compat_command_busy_refuses_without_queueing_or_losing_input() {
        let mut chat = chat_with("/review x");
        chat.set_project_commands(project_compat_command_catalog());
        chat.busy = true;
        assert!(matches!(
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Action::Status(_))
        ));
        assert_eq!(chat.input, "/review x");
        assert!(chat.queued_prompts.is_empty());
    }

    #[test]
    fn slash_prefix_opens_palette() {
        let chat = chat_with("/mod");
        assert!(ChatComponent::default().slash_matches().is_empty());
        let m = chat.slash_matches();
        assert_eq!(m.first().map(|c| c.name.as_str()), Some("/model"));
        // A message that merely contains a slash mid-text is not command mode.
        assert!(chat_with("/model with args").slash_matches().is_empty());
    }

    #[test]
    fn restart_slash_yields_restart_even_when_busy() {
        let mut chat = ChatComponent {
            busy: true,
            ..ChatComponent::default()
        };
        assert!(chat.is_busy());
        assert!(matches!(
            chat.run_slash("/restart", ""),
            Some(Action::Restart)
        ));
        assert!(chat.is_busy(), "restart must not cancel the turn");
    }

    #[test]
    fn enter_on_quit_command_emits_quit() {
        let mut chat = chat_with("/quit");
        let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(act, Some(Action::Quit)));
        assert!(chat.input.is_empty(), "composer clears after a command");
    }

    #[test]
    fn enter_on_clear_command_clears_transcript_and_does_not_submit() {
        let mut chat = chat_with("/clear");
        chat.turns.push(Turn::User("hello".into()));
        let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        // No SubmitPrompt — the menu intercepts Enter.
        assert!(!matches!(act, Some(Action::SubmitPrompt { .. })));
        assert!(chat.turns.is_empty(), "/clear empties the transcript");
    }

    #[test]
    fn help_command_pushes_transcript_block() {
        let mut chat = chat_with("/help");
        chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(chat.turns.len(), 1);
        assert!(matches!(&chat.turns[0], Turn::Notice(s) if s.contains("/quit")));
    }

    #[test]
    fn arrows_move_palette_selection() {
        let mut chat = chat_with("/"); // all commands shown
        chat.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(chat.menu_sel, 1);
        chat.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(chat.menu_sel, 0);
    }

    #[test]
    fn esc_dismisses_palette() {
        let mut chat = chat_with("/quit");
        chat.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(chat.input.is_empty());
    }

    #[test]
    fn slash_new_clears_and_requests_new_session() {
        let mut chat = ChatComponent::default();
        chat.turns.push(Turn::User("hi".into()));
        let act = chat.run_slash("/new", "");
        assert!(chat.turns.is_empty(), "/new wipes the transcript");
        assert!(matches!(act, Some(Action::RequestNewSession { cwd: None })));
    }

    #[test]
    fn slash_new_during_a_turn_keeps_active_rows_until_app_settles_it() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.turns.push(Turn::User("active prompt".into()));
        chat.seed_queued_prompt_for_test("discarded follow-up");

        let action = chat.run_slash("/new", "");

        assert!(matches!(
            action,
            Some(Action::RequestNewSession { cwd: None })
        ));
        assert!(chat.is_busy(), "the active turn remains authoritative");
        assert!(
            chat.turns
                .iter()
                .any(|turn| matches!(turn, Turn::User(text) if text == "active prompt")),
            "rows used by the active turn remain visible until settlement"
        );
        assert!(
            chat.queued_prompts.is_empty(),
            "old follow-ups cannot run after /new"
        );
    }

    #[test]
    fn slash_rename_requires_title_and_preserves_spaces() {
        let mut chat = ChatComponent::default();
        assert!(matches!(
            chat.run_slash("/rename", ""),
            Some(Action::Status(_))
        ));
        assert!(
            matches!(chat.run_slash("/rename", "  New project title  "), Some(Action::SetSessionTitle(title)) if title == "New project title")
        );
    }

    #[test]
    fn slash_mcp_hands_over_the_whole_line() {
        let mut chat = ChatComponent::default();
        assert!(matches!(
            chat.run_slash("/mcp", "test notes"),
            Some(Action::Mcp(line)) if line == "test notes"
        ));
    }

    #[test]
    fn slash_model_routes_arg_and_usage() {
        let mut chat = ChatComponent::default();
        match chat.run_slash("/model", "anthropic/claude-opus-4-8") {
            Some(Action::SetModel(id)) => assert_eq!(id, "anthropic/claude-opus-4-8"),
            other => panic!("expected SetModel, got {other:?}"),
        }
        // Bare `/model` (and `/models`) open the picker — nobody memorizes ids.
        assert!(matches!(
            chat.run_slash("/model", ""),
            Some(Action::OpenModels)
        ));
        assert!(matches!(
            chat.run_slash("/models", ""),
            Some(Action::OpenModels)
        ));
    }

    #[test]
    fn slash_extensions_opens_its_panel() {
        let mut chat = ChatComponent::default();
        assert!(matches!(
            chat.run_slash("/extensions", ""),
            Some(Action::Inspect(Topic::Extensions))
        ));
        assert!(chat.turns.is_empty());
    }

    #[test]
    fn slash_thinking_routes_levels_and_usage() {
        let mut chat = ChatComponent::default();
        match chat.run_slash("/thinking", "high") {
            Some(Action::SetThinking(Some(ThinkingLevel::High))) => {}
            other => panic!("expected SetThinking(high), got {other:?}"),
        }
        match chat.run_slash("/thinking", "max") {
            Some(Action::SetThinking(Some(ThinkingLevel::Max))) => {}
            other => panic!("expected SetThinking(max), got {other:?}"),
        }
        match chat.run_slash("/thinking", "default") {
            Some(Action::SetThinking(None)) => {}
            other => panic!("expected SetThinking(default), got {other:?}"),
        }
        match chat.run_slash("/thinking", "") {
            Some(Action::Status(s)) => assert!(s.contains("usage: /thinking"), "got: {s}"),
            other => panic!("expected usage Status, got {other:?}"),
        }
    }

    #[test]
    fn slash_login_without_args_opens_providers_popup() {
        // Bare `/login` opens the provider popup (OAuth + API keys); the
        // direct browser flow is still reachable via `/login claude|codex`.
        let mut chat = ChatComponent::default();

        let act = chat.run_slash("/login", "");

        assert!(matches!(act, Some(Action::OpenProviders)));
    }

    #[test]
    fn slash_login_for_subscription_cli_points_at_its_own_command() {
        // `/login grok` cannot start a browser flow; it answers with the CLI's
        // own command instead of the generic usage string.
        let mut chat = ChatComponent::default();

        let act = chat.run_slash("/login", "grok");
        assert!(matches!(act, Some(Action::Status(msg)) if msg.contains("grok login")));

        let act = chat.run_slash("/login", "antigravity");
        assert!(matches!(act, Some(Action::Status(msg)) if msg.contains("agy login")));

        // Unknown targets still get the usage line.
        let act = chat.run_slash("/login", "bogus");
        assert!(matches!(act, Some(Action::Status(msg)) if msg.starts_with("usage:")));
    }

    #[test]
    fn slash_providers_opens_popup() {
        let mut chat = ChatComponent::default();

        let act = chat.run_slash("/providers", "");

        assert!(matches!(act, Some(Action::OpenProviders)));
    }

    #[test]
    fn slash_resume_opens_picker_and_sessions_focuses_the_rail() {
        let mut chat = ChatComponent::default();
        assert!(matches!(
            chat.run_slash("/resume", ""),
            Some(Action::OpenResume)
        ));
        assert!(matches!(
            chat.run_slash("/flow", ""),
            Some(Action::Navigate(Nav::Flow))
        ));
        assert!(matches!(
            chat.run_slash("/sessions", ""),
            Some(Action::Navigate(Nav::Sessions))
        ));
    }

    #[test]
    fn slash_surface_handoffs_emit_intent() {
        // `/web` and `/desk` route to the app, which owns the bound session
        // id and the OS handoff.
        let mut chat = ChatComponent::default();

        assert!(matches!(
            chat.run_slash("/web", ""),
            Some(Action::OpenInSurface(SurfaceTarget::Web))
        ));
        assert!(matches!(
            chat.run_slash("/desk", ""),
            Some(Action::OpenInSurface(SurfaceTarget::Desktop))
        ));
        assert!(matches!(
            chat.run_slash("/beam", ""),
            Some(Action::BeamSession)
        ));
        assert!(matches!(
            chat.run_slash("/connect", ""),
            Some(Action::Connect(ConnectAction::Open))
        ));
        assert!(matches!(
            chat.run_slash("/devices", ""),
            Some(Action::Devices(DevicesAction::Open))
        ));
    }

    #[test]
    fn slash_cd_hands_the_raw_path_to_the_app() {
        // The chat doesn't know the workspace root, so it must not try to
        // resolve or validate — it forwards the trimmed argument and lets the
        // app (which owns the root) decide. Bare `/cd` forwards an empty
        // string, which the app answers with the current root.
        let mut chat = ChatComponent::default();

        assert!(matches!(
            chat.run_slash("/cd", "  ../sibling  "),
            Some(Action::SwitchProject(p)) if p == "../sibling"
        ));
        assert!(matches!(
            chat.run_slash("/cd", ""),
            Some(Action::SwitchProject(p)) if p.is_empty()
        ));
    }

    #[test]
    fn beam_ready_pushes_qr_and_url_into_the_transcript() {
        let mut chat = ChatComponent::default();
        let url = "https://ocean.agentsworld.org/?session=11111111-2222-4333-8444-555555555555";

        chat.update(&Action::BeamReady {
            url: url.to_string(),
        });

        let Some(Turn::Notice(body)) = chat.turns.last() else {
            panic!("beam should push an assistant turn");
        };
        // The fenced QR block (half-block glyphs) and the copyable URL both
        // land in the transcript.
        assert!(body.contains("```"), "QR must ride in a code fence: {body}");
        assert!(body.contains('█'), "inverted QR rows expected: {body}");
        assert!(body.contains(url), "the URL line is the fallback: {body}");
    }

    #[test]
    fn qr_lines_are_rectangular_and_input_specific() {
        let a = ChatComponent::qr_lines("https://example.com/?session=abc").unwrap();
        let b = ChatComponent::qr_lines("https://example.com/?session=xyz").unwrap();

        assert!(!a.is_empty());
        let width = a[0].chars().count();
        assert!(width >= 21, "a scannable code needs room: {width}");
        assert!(
            a.iter().all(|row| row.chars().count() == width),
            "QR rows must stay rectangular or the scan corrupts"
        );
        assert!(a
            .iter()
            .flat_map(|row| row.chars())
            .all(|c| matches!(c, ' ' | '█' | '▀' | '▄')));
        assert_ne!(a, b, "different payloads must render different codes");
    }

    #[test]
    fn slash_permissions_opens_picker_even_while_a_turn_is_blocked() {
        let mut chat = chat_with("/permissions");
        chat.busy = true;

        let act = chat.handle_key(key(KeyCode::Enter));

        assert!(matches!(act, Some(Action::OpenPermissions)));
        assert!(chat.busy, "opening policy must not falsify turn lifecycle");
    }

    #[test]
    fn slash_copy_uses_last_reply() {
        let mut chat = ChatComponent::default();
        assert!(matches!(
            chat.run_slash("/copy", ""),
            Some(Action::Status(_))
        )); // nothing yet
        chat.turns.push(Turn::Assistant("the answer".into()));
        match chat.run_slash("/copy", "") {
            Some(Action::CopyToClipboard(t)) => assert_eq!(t, "the answer"),
            other => panic!("expected CopyToClipboard, got {other:?}"),
        }
    }

    /// `/help`, `/beam` and command hints land in the transcript, but they are
    /// Ocean's own text. `/copy` used to copy the command list instead of the
    /// model's reply once any of them had run.
    #[test]
    fn slash_copy_skips_text_ocean_wrote_itself() {
        let mut chat = ChatComponent::default();
        chat.turns.push(Turn::Assistant("the answer".into()));
        chat.run_slash("/help", "");
        assert!(matches!(chat.turns.last(), Some(Turn::Notice(_))));
        match chat.run_slash("/copy", "") {
            Some(Action::CopyToClipboard(t)) => assert_eq!(t, "the answer"),
            other => panic!("expected CopyToClipboard, got {other:?}"),
        }

        // A reply still streaming after `/help` starts its own block instead of
        // being glued onto the command list.
        chat.push_assistant(" continues");
        assert!(matches!(chat.turns.last(), Some(Turn::Assistant(s)) if s == " continues"));
        assert!(
            matches!(&chat.turns[1], Turn::Notice(s) if !s.contains("continues")),
            "streamed text must not append to Ocean's own block"
        );
        // The notice split the reply on screen; `/copy` still returns all of it.
        match chat.run_slash("/copy", "") {
            Some(Action::CopyToClipboard(t)) => assert_eq!(t, "the answer continues"),
            other => panic!("expected CopyToClipboard, got {other:?}"),
        }

        // An earlier reply, on the far side of the next prompt, is not part of it.
        chat.turns.push(Turn::User("next question".into()));
        chat.push_assistant("second answer");
        assert_eq!(chat.last_reply().as_deref(), Some("second answer"));
    }

    /// A resumed or re-synced transcript lists each round's visible text as its
    /// own assistant block, with the tool rows between them gone. Those are
    /// separate messages: `/copy` returns the last one, not the turn's interim
    /// narration glued to the answer.
    #[test]
    fn slash_copy_never_merges_adjacent_messages_from_history() {
        let mut chat = ChatComponent::default();
        chat.turns.push(Turn::User("fix the test".into()));
        chat.turns
            .push(Turn::Assistant("I'll look at the test first.".into()));
        chat.turns.push(Turn::Assistant(
            "Fixed: the off-by-one was in range.".into(),
        ));
        assert_eq!(
            chat.last_reply().as_deref(),
            Some("Fixed: the off-by-one was in range.")
        );

        // A notice after the answer does not reach back past it either.
        chat.run_slash("/help", "");
        assert_eq!(
            chat.last_reply().as_deref(),
            Some("Fixed: the off-by-one was in range.")
        );
    }

    /// Clearing the view is not ending the turn. `/clear` used to drop `busy`,
    /// after which `/stop` answered "nothing is running" and Esc did nothing
    /// while the daemon kept executing tools.
    #[test]
    fn clear_during_a_running_turn_keeps_it_stoppable() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.turns.push(Turn::User("long task".into()));
        chat.turns.push(Turn::Assistant("working".into()));
        chat.input = "queued follow-up".into();
        let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert_eq!(chat.queued_prompts.len(), 1);

        assert!(chat.run_slash("/clear", "").is_none());
        assert!(
            !chat
                .turns
                .iter()
                .any(|turn| matches!(turn, Turn::User(_) | Turn::Assistant(_))),
            "the visible transcript is cleared"
        );
        assert!(chat.busy, "the turn is still running");
        assert_eq!(chat.queued_prompts.len(), 1, "its queue is untouched");
        // The queue's row is the only sign a prompt is waiting, so it stays.
        assert!(
            matches!(chat.turns.as_slice(), [Turn::Queued(text)] if text == "queued follow-up"),
            "a queued follow-up must stay visible"
        );
        // Esc and /stop both still reach the running turn.
        assert!(matches!(
            chat.handle_key(key(KeyCode::Esc)),
            Some(Action::InterruptTurn)
        ));
        assert!(matches!(
            chat.run_slash("/stop", ""),
            Some(Action::InterruptTurn)
        ));
    }

    /// The follow-up queued before a busy `/clear` still runs when the turn
    /// ends, and it runs in plain sight.
    #[test]
    fn follow_up_queued_before_a_busy_clear_still_runs_visibly() {
        let mut chat = ChatComponent {
            busy: true,
            input: "then run the migration".into(),
            ..Default::default()
        };
        let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert!(chat.run_slash("/clear", "").is_none());

        let next = chat.update(&turn_finished(AgentTurnStatus::Completed, None));
        assert!(matches!(
            next,
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "then run the migration"
        ));
        assert!(
            chat.turns
                .iter()
                .any(|turn| matches!(turn, Turn::User(text) if text == "then run the migration")),
            "the promoted prompt must show as a user row"
        );
    }

    /// Even with no row to convert, a promoted prompt is shown, never run
    /// silently.
    #[test]
    fn promoted_prompt_without_a_queued_row_still_gets_a_user_row() {
        let mut chat = ChatComponent::default();
        chat.queued_prompts.push_back("orphaned".to_string());
        let next = chat.submit_next_queued_prompt();
        assert!(matches!(
            next,
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "orphaned"
        ));
        assert!(matches!(chat.turns.as_slice(), [Turn::User(text)] if text == "orphaned"));
    }

    /// A turn blocked on approval keeps its card through `/clear`: the card is
    /// what ⌃Y/⌃N act on, and without it the turn waits with no way to answer.
    #[test]
    fn clear_during_a_running_turn_keeps_a_pending_approval_card() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        let pending = PermissionId::new_v4();
        chat.turns
            .push(Turn::Assistant("about to run a command".into()));
        chat.turns.push(Turn::Permission {
            permission_id: PermissionId::new_v4(),
            request_id: None,
            tool: "bash".into(),
            does: "already answered".into(),
            card: permission_card("bash", &json!({}), None),
            can_always_allow: false,
            resolved: Some((true, "allowed".into())),
        });
        chat.turns.push(Turn::Permission {
            permission_id: pending,
            request_id: None,
            tool: "bash".into(),
            does: "rm -rf build".into(),
            card: permission_card("bash", &json!({}), None),
            can_always_allow: false,
            resolved: None,
        });

        assert!(chat.run_slash("/clear", "").is_none());
        assert_eq!(chat.waiting_permissions(), [pending]);
        assert_eq!(chat.turns.len(), 1, "only the undecided card remains");
    }

    #[test]
    fn clear_when_idle_still_drops_the_queue() {
        let mut chat = ChatComponent::default();
        chat.queued_prompts.push_back("left over".to_string());
        chat.turns.push(Turn::Queued("left over".into()));
        chat.turns.push(Turn::Assistant("done".into()));
        chat.queued_prompts_paused = true;
        assert!(chat.run_slash("/clear", "").is_none());
        assert!(chat.turns.is_empty());
        assert!(chat.queued_prompts.is_empty());
        assert!(!chat.queued_prompts_paused, "the pause goes with the queue");
        assert!(!chat.busy);
    }

    #[test]
    fn command_names_are_case_insensitive() {
        let mut chat = chat_with("/Model gpt-5.5");
        let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(&act, Some(Action::SetModel(id)) if id == "gpt-5.5"),
            "expected SetModel, got {act:?}"
        );

        // A path is still a prompt, whatever its case.
        let mut chat = chat_with("/Users/me/notes.md summarize this");
        let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(&act, Some(Action::SubmitPrompt { .. })),
            "expected a prompt, got {act:?}"
        );
    }

    #[test]
    fn goal_command_parses_every_form() {
        let mut chat = ChatComponent::default();
        let set = |text: &str| Some(SessionGoalUpdate::Set { text: text.into() });
        for (args, expected) in [
            ("", None),
            ("  ", None),
            ("done", Some(SessionGoalUpdate::Complete)),
            (" Clear ", Some(SessionGoalUpdate::Clear)),
            (" Ship  it\ntoday ", set("Ship  it\ntoday")),
            ("done with the parser", set("done with the parser")),
        ] {
            let action = chat.run_slash("/goal", args);
            assert!(
                matches!(&action, Some(Action::Goal(update)) if *update == expected),
                "{args:?}: {action:?}"
            );
        }
    }

    #[test]
    fn jobs_are_shown_and_stopped() {
        let mut chat = ChatComponent::default();
        let mut run = |name, args| chat.run_slash(name, args);
        assert!(matches!(
            run("/jobs", " "),
            Some(Action::Inspect(Topic::Jobs))
        ));
        assert!(matches!(
            run("/status", ""),
            Some(Action::Inspect(Topic::Status))
        ));
        let stop = run("/jobs", "stop 12");
        assert!(matches!(stop, Some(Action::StopJobs(Some(12)))));
        for args in ["stop", "stop it", "12"] {
            assert!(
                matches!(run("/jobs", args), Some(Action::Status(_))),
                "{args}"
            );
        }
        assert!(matches!(run("/stop", ""), Some(Action::StopJobs(None))));
        let helper = run("/stop", " 91aa ");
        assert!(matches!(helper, Some(Action::StopHelper(name)) if name == "91aa"));
    }

    #[test]
    fn every_listed_command_does_something() {
        for command in slash::COMMANDS {
            let action = ChatComponent::default().run_slash(command.name, "");
            if let Some(Action::Status(status)) = action {
                assert!(!status.contains("unknown"), "{status}");
                assert!(!status.contains("not wired"), "{status}");
            }
        }
    }

    #[test]
    fn a_handover_note_reaches_the_daemon_and_the_history() {
        let mut chat = chat_with_hist(&["earlier prompt"]);
        let typed = "/handoff Ship the parser\nthen its docs";
        chat.input = typed.into();
        let action = chat.handle_key(key(KeyCode::Enter));
        assert!(
            matches!(&action, Some(Action::Handoff(note)) if note == "Ship the parser\nthen its docs"),
            "{action:?}"
        );
        chat.handle_key(key(KeyCode::Up));
        assert_eq!(chat.input, typed);

        let entries = chat.history.len();
        let action = chat.run_slash("/handoff", " ");
        assert!(matches!(&action, Some(Action::Handoff(note)) if note.is_empty()));
        assert_eq!(chat.history.len(), entries);
    }

    #[test]
    fn a_written_handover_opens_on_a_click() {
        let root = temp_workspace("handover").canonicalize().unwrap();
        let path = root.join("docs/next.handoff.md");
        std::fs::write(&path, "next").unwrap();
        let mut chat = ChatComponent::default();
        chat.set_mention_root(root.clone());
        chat.push_handoff(path.to_str().unwrap());
        let shown = render_chat_to_string(&mut chat, 200, 12);
        assert!(shown.contains(path.to_str().unwrap()), "{shown}");
        let hit = chat.link_hits.first().cloned().expect("visible link");
        let action = click_at(&mut chat, hit.col_start, hit.row);
        assert!(matches!(action, Some(Action::OpenFile(opened)) if opened == path));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The daemon refuses a goal while a turn runs and one that is too long.
    #[test]
    fn a_typed_goal_can_be_recalled_after_a_refusal() {
        let mut chat = chat_with_hist(&["earlier prompt"]);
        for busy in [false, true] {
            chat.busy = busy;
            let typed = format!("/goal keep the redirects\nworking {busy}");
            chat.input = typed.clone();
            let action = chat.handle_key(key(KeyCode::Enter));
            assert!(matches!(action, Some(Action::Goal(Some(_)))), "{action:?}");
            assert_eq!(chat.input, "");
            chat.handle_key(key(KeyCode::Up));
            assert_eq!(chat.input, typed);
        }
        // Showing or ending the goal leaves nothing worth recalling.
        let entries = chat.history.len();
        for args in ["", "done", "clear"] {
            chat.run_slash("/goal", args);
        }
        assert_eq!(chat.history.len(), entries);
    }

    #[test]
    fn a_shown_goal_lands_in_the_transcript() {
        let mut chat = ChatComponent::default();
        chat.push_goal(&SessionGoal {
            text: "ship\x1b[31m it\nthen rest".into(),
            status: SessionGoalStatus::Done,
            created_ms: 1,
            updated_ms: 1,
        });
        assert!(
            matches!(&chat.turns[0], Turn::Notice(text) if text == "# session goal · done\n\nship[31m it\nthen rest")
        );
    }

    #[test]
    fn compact_command_routes_to_daemon_action() {
        let mut chat = ChatComponent::default();
        assert!(matches!(
            chat.run_slash("/compact", ""),
            Some(Action::CompactSession)
        ));
    }

    #[test]
    fn escape_while_busy_requests_interrupt() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        assert!(matches!(
            chat.handle_key(key(KeyCode::Esc)),
            Some(Action::InterruptTurn)
        ));
        assert!(
            chat.busy,
            "only TurnFinished may clear the authoritative lifecycle"
        );
    }

    #[test]
    fn typed_command_line_routes_not_submits() {
        // A typed `/model <id>\n` line invokes the command instead of sending.
        let mut chat = chat_with("/model anthropic/claude-opus-4-8");
        let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(act, Some(Action::SetModel(_))));
        assert!(
            chat.turns.is_empty(),
            "command line must not become a User turn"
        );
        // A `/`-path that is NOT a command still sends as a normal message.
        let mut chat2 = chat_with("/etc/hosts is a file");
        let act2 = chat2.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(act2, Some(Action::SubmitPrompt { .. })));
    }

    #[test]
    fn typed_login_codex_routes_login_action_not_user_turn() {
        let mut chat = chat_with("/login codex");

        let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(matches!(act, Some(Action::Login(LoginTarget::Codex(None)))));
        assert!(
            chat.turns.is_empty(),
            "command line must not become a User turn"
        );
    }

    #[test]
    fn typed_login_provider_with_label_routes_backup_login() {
        let mut codex = chat_with("/login codex 2");
        let codex_action = codex.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            codex_action,
            Some(Action::Login(LoginTarget::Codex(Some(label)))) if label == "2"
        ));

        let mut claude = chat_with("/login claude work");
        let claude_action = claude.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            claude_action,
            Some(Action::Login(LoginTarget::Claude(Some(label)))) if label == "work"
        ));

        let mut plan = chat_with("/login chatgpt work");
        let plan_action = plan.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            plan_action,
            Some(Action::Login(LoginTarget::ChatGptPlan(Some(label)))) if label == "work"
        ));
    }

    #[test]
    fn typed_login_rejects_invalid_backup_labels() {
        for label in ["main", "has.dot", "123456789012345678901234567890123"] {
            let mut chat = chat_with(&format!("/login codex {label}"));
            let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert!(matches!(
                act,
                Some(Action::Status(message))
                    if message == "usage: /login [claude|codex|chatgpt] [label]"
            ));
        }
    }

    #[test]
    fn typed_login_chatgpt_routes_to_plan_oauth_not_codex() {
        let mut chat = chat_with("/login chatgpt");

        let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        assert!(matches!(
            act,
            Some(Action::Login(LoginTarget::ChatGptPlan(None)))
        ));
        assert!(chat.turns.is_empty());
    }

    #[test]
    fn foreign_extension_is_ignored() {
        let mut chat = ChatComponent::default();
        chat.update(&extension("longhouse", json!({ "note": "not for us" })));
        chat.update(&extension("advisor", json!({ "note": 42 })));
        assert!(chat.turns.is_empty());
    }

    // ── composer history + kill ring (W2 slice) ───────────────────────────────

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }
    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn type_chars(chat: &mut ChatComponent, text: &str) {
        for c in text.chars() {
            chat.handle_key(key(KeyCode::Char(c)));
        }
    }

    fn press_left(chat: &mut ChatComponent, count: usize) {
        for _ in 0..count {
            chat.handle_key(key(KeyCode::Left));
        }
    }

    fn composer_rows(chat: &mut ChatComponent, width: u16, height: u16) -> Vec<String> {
        let screen = render_chat_to_string(chat, width, height);
        let bar = g("▎", "|");
        let mut rows: Vec<String> = screen
            .lines()
            .rev()
            .take_while(|line| line.starts_with(bar))
            .map(|line| line.chars().skip(2).collect::<String>())
            .map(|line| line.trim_end().to_string())
            .collect();
        rows.reverse();
        rows
    }

    #[test]
    fn review_regression_model_command_trims_extra_whitespace() {
        let mut chat = chat_with("/model  anthropic/claude-opus-4-8");

        let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        match act {
            Some(Action::SetModel(id)) => assert_eq!(id, "anthropic/claude-opus-4-8"),
            other => panic!("expected SetModel, got {other:?}"),
        }
    }

    #[test]
    fn review_regression_slash_tab_completion_resets_cursor_to_command_end() {
        let mut chat = chat_with("/mod");

        press_left(&mut chat, 1);
        chat.handle_key(key(KeyCode::Tab));
        type_chars(&mut chat, "!");

        assert_eq!(chat.input, "/model!");
    }

    #[test]
    fn review_regression_mention_tab_completion_uses_token_at_cursor_and_preserves_suffix() {
        let mut chat = chat_with("fix @src now");
        chat.mention_index = Some(vec!["src/main.rs".to_string()]);

        press_left(&mut chat, 4);
        let wants_tab = chat.wants_tab();
        chat.handle_key(key(KeyCode::Tab));
        type_chars(&mut chat, "X");

        assert_eq!(
            (wants_tab, chat.input.as_str()),
            (true, "fix @src/main.rs Xnow")
        );
    }

    #[test]
    fn review_regression_mention_after_multibyte_whitespace_is_utf8_safe() {
        let mut chat = chat_with("fix\u{00a0}@src now");
        chat.mention_index = Some(vec!["src/main.rs".to_string()]);

        press_left(&mut chat, 4);
        let wants_tab = chat.wants_tab();
        chat.handle_key(key(KeyCode::Tab));

        assert_eq!(
            (wants_tab, chat.input.as_str()),
            (true, "fix\u{00a0}@src/main.rs now")
        );
    }

    #[test]
    fn review_regression_mention_preserves_multiline_suffix_whitespace() {
        let mut chat = chat_with("fix @src\n  now");
        chat.mention_index = Some(vec!["src/main.rs".to_string()]);

        press_left(&mut chat, 6);
        chat.handle_key(key(KeyCode::Tab));
        type_chars(&mut chat, "X");

        assert_eq!(chat.input, "fix @src/main.rs\n  Xnow");
    }

    #[test]
    fn cursor_readline_left_right_insert_at_cursor() {
        let mut chat = chat_with("abcd");

        press_left(&mut chat, 2);
        type_chars(&mut chat, "X");
        chat.handle_key(key(KeyCode::Right));
        type_chars(&mut chat, "Y");

        assert_eq!(chat.input, "abXcYd");
    }

    #[test]
    fn cursor_readline_ctrl_b_ctrl_f_move_by_character() {
        let mut chat = chat_with("rust");

        chat.handle_key(ctrl('b'));
        chat.handle_key(ctrl('b'));
        type_chars(&mut chat, "X");
        chat.handle_key(ctrl('f'));
        type_chars(&mut chat, "Y");

        assert_eq!(chat.input, "ruXsYt");
    }

    #[test]
    fn cursor_readline_backspace_delete_and_ctrl_d_edit_at_cursor() {
        let mut chat = chat_with("abcd");

        press_left(&mut chat, 2);
        chat.handle_key(key(KeyCode::Backspace));
        assert_eq!(chat.input, "acd", "backspace removes the char before point");

        chat.handle_key(key(KeyCode::Delete));
        assert_eq!(chat.input, "ad", "delete removes the char at point");

        chat.handle_key(ctrl('d'));
        assert_eq!(chat.input, "a", "⌃D also deletes the char at point");
    }

    #[test]
    fn cursor_readline_home_end_and_ctrl_a_ctrl_e_render_cursor_position() {
        let cursor = g("▏", "_");
        let mut chat = chat_with("abc");

        chat.handle_key(key(KeyCode::Home));
        assert_eq!(composer_rows(&mut chat, 20, 8)[0], format!("{cursor}abc"));

        chat.handle_key(key(KeyCode::End));
        assert_eq!(composer_rows(&mut chat, 20, 8)[0], format!("abc{cursor}"));

        chat.handle_key(ctrl('a'));
        assert_eq!(composer_rows(&mut chat, 20, 8)[0], format!("{cursor}abc"));

        chat.handle_key(ctrl('e'));
        assert_eq!(composer_rows(&mut chat, 20, 8)[0], format!("abc{cursor}"));
    }

    #[test]
    fn cursor_readline_multiline_home_end_are_current_line_boundaries() {
        let mut chat = chat_with("one\ntwo three");

        press_left(&mut chat, 5);
        chat.handle_key(key(KeyCode::Home));
        type_chars(&mut chat, ">");
        chat.handle_key(key(KeyCode::End));
        type_chars(&mut chat, "<");

        assert_eq!(chat.input, "one\n>two three<");
    }

    #[test]
    fn cursor_readline_ctrl_k_u_w_and_yank_use_cursor_position() {
        let mut word_kill = chat_with("alpha beta gamma");
        press_left(&mut word_kill, 5);
        word_kill.handle_key(ctrl('w'));
        assert_eq!(word_kill.input, "alpha gamma");
        assert_eq!(
            word_kill.kill_ring.last().map(String::as_str),
            Some("beta ")
        );

        word_kill.handle_key(ctrl('y'));
        assert_eq!(word_kill.input, "alpha beta gamma");

        let mut prefix_kill = chat_with("alpha beta gamma");
        press_left(&mut prefix_kill, 5);
        prefix_kill.handle_key(ctrl('u'));
        assert_eq!(prefix_kill.input, "gamma");
        assert_eq!(
            prefix_kill.kill_ring.last().map(String::as_str),
            Some("alpha beta ")
        );

        let mut tail_kill = chat_with("alpha beta gamma");
        press_left(&mut tail_kill, 5);
        tail_kill.handle_key(ctrl('k'));
        assert_eq!(tail_kill.input, "alpha beta ");
        assert_eq!(
            tail_kill.kill_ring.last().map(String::as_str),
            Some("gamma")
        );
    }

    #[test]
    fn cursor_readline_multiline_ctrl_u_kills_only_current_line_prefix() {
        let mut chat = chat_with("first line\nsecond part");

        press_left(&mut chat, 4);
        chat.handle_key(ctrl('u'));

        assert_eq!(chat.input, "first line\npart");
        assert_eq!(chat.kill_ring.last().map(String::as_str), Some("second "));
    }

    #[test]
    fn cursor_readline_ctrl_l_clears_idle_transcript_preserving_composer_and_cursor() {
        let mut chat = chat_with("abc");
        chat.turns.push(Turn::User("old prompt".into()));

        chat.handle_key(key(KeyCode::Left));
        chat.handle_key(ctrl('l'));

        assert!(chat.turns.is_empty(), "⌃L clears an idle transcript");
        assert_eq!(chat.input, "abc", "⌃L preserves composer text");

        type_chars(&mut chat, "X");
        assert_eq!(chat.input, "abXc", "⌃L preserves cursor position");
    }

    #[test]
    fn cursor_readline_ctrl_l_noops_while_busy() {
        let mut chat = chat_with("abc");
        chat.busy = true;
        chat.turns.push(Turn::User("streaming prompt".into()));

        chat.handle_key(ctrl('l'));

        assert_eq!(chat.turns.len(), 1, "busy transcript is not cleared");
        assert_eq!(chat.input, "abc", "busy ⌃L preserves composer text");
    }

    #[test]
    fn cursor_readline_unicode_editing_treats_wide_chars_as_characters() {
        let mut chat = chat_with("a你🙂b");

        chat.handle_key(key(KeyCode::Left));
        chat.handle_key(key(KeyCode::Backspace));
        assert_eq!(chat.input, "a你b", "backspace removes one Unicode scalar");

        chat.handle_key(key(KeyCode::Delete));
        assert_eq!(
            chat.input, "a你",
            "delete removes the Unicode char at point"
        );
    }

    #[test]
    fn cursor_readline_render_wraps_cjk_emoji_before_cursor_by_visual_width() {
        let cursor = g("▏", "_");
        let mut chat = chat_with("你🙂ab");

        chat.handle_key(key(KeyCode::Left));

        assert_eq!(
            composer_rows(&mut chat, 8, 8),
            vec![format!("你 🙂 a{cursor}"), "b".to_string(), String::new()]
        );
    }

    #[test]
    fn cursor_readline_render_can_place_cursor_on_wrapped_line_before_later_input() {
        let cursor = g("▏", "_");
        let mut chat = chat_with("abcdefghijk\nzz");

        press_left(&mut chat, 3);

        assert_eq!(
            composer_rows(&mut chat, 12, 10),
            vec![
                "abcdefghij".to_string(),
                format!("k{cursor}"),
                "zz".to_string(),
                String::new()
            ]
        );
    }

    /// A chat seeded with an in-memory prompt history (no disk I/O: the default
    /// `PromptHistory` has no backing file, so `push` never persists).
    fn chat_with_hist(entries: &[&str]) -> ChatComponent {
        let mut chat = ChatComponent::default();
        for e in entries {
            chat.history.push(e);
        }
        chat
    }

    #[test]
    fn up_down_walks_history_when_composer_empty() {
        let mut chat = chat_with_hist(&["first", "second"]);
        chat.handle_key(key(KeyCode::Up)); // → newest
        assert_eq!(chat.input, "second");
        chat.handle_key(key(KeyCode::Up)); // → older
        assert_eq!(chat.input, "first");
        chat.handle_key(key(KeyCode::Up)); // clamps at oldest
        assert_eq!(chat.input, "first");
        chat.handle_key(key(KeyCode::Down)); // → newer
        assert_eq!(chat.input, "second");
        chat.handle_key(key(KeyCode::Down)); // past newest → restore draft (empty)
        assert_eq!(chat.input, "");
        assert!(chat.history_idx.is_none());
    }

    #[test]
    fn up_down_do_not_hijack_a_draft() {
        let mut chat = chat_with_hist(&["recall me"]);
        chat.input = "in-progress draft".into();
        chat.handle_key(key(KeyCode::Up));
        assert_eq!(
            chat.input, "in-progress draft",
            "↑ must not clobber a draft"
        );
        chat.handle_key(key(KeyCode::Down));
        assert_eq!(
            chat.input, "in-progress draft",
            "↓ no-ops when not navigating"
        );
    }

    #[test]
    fn history_dedupes_and_persists_on_submit() {
        let mut chat = chat_with("build it");
        chat.handle_key(key(KeyCode::Enter));
        chat.input = "build it".into(); // consecutive repeat
        chat.handle_key(key(KeyCode::Enter));
        assert_eq!(chat.history.len(), 1, "consecutive repeat is deduped");
        // ↑ recalls the submitted prompt.
        chat.handle_key(key(KeyCode::Up));
        assert_eq!(chat.input, "build it");
    }

    #[test]
    fn ctrl_r_opens_fuzzy_history_search_reusing_slash_scorer() {
        let mut chat = chat_with_hist(&["cargo build", "git status", "cargo test"]);
        chat.handle_key(ctrl('r'));
        assert!(chat.search.is_some(), "⌃R opens the search overlay");
        for c in "crg".chars() {
            chat.handle_key(key(KeyCode::Char(c)));
        }
        // Fuzzy subsequence "crg" hits both cargo entries, newest first; the
        // ranking reuses slash::subseq_score.
        let texts: Vec<&str> = chat
            .search_matches()
            .iter()
            .map(|&i| chat.history.get(i).unwrap())
            .collect();
        assert_eq!(texts, vec!["cargo test", "cargo build"]);
        // Enter inserts the selected (top) match into the composer and closes.
        chat.handle_key(key(KeyCode::Enter));
        assert_eq!(chat.input, "cargo test");
        assert!(chat.search.is_none());
    }

    #[test]
    fn ctrl_r_search_esc_dismisses_without_touching_composer() {
        let mut chat = chat_with_hist(&["something"]);
        chat.input = "keep me".into();
        chat.handle_key(ctrl('r'));
        chat.handle_key(key(KeyCode::Esc));
        assert!(chat.search.is_none());
        assert_eq!(chat.input, "keep me");
    }

    #[test]
    fn kill_to_start_then_yank_roundtrips() {
        let mut chat = chat_with("hello world");
        chat.handle_key(ctrl('u'));
        assert_eq!(chat.input, "");
        assert_eq!(
            chat.kill_ring.last().map(String::as_str),
            Some("hello world")
        );
        chat.handle_key(ctrl('y'));
        assert_eq!(
            chat.input, "hello world",
            "⌃Y yanks the newest kill at the end"
        );
    }

    #[test]
    fn cursor_readline_ctrl_k_at_end_is_noop_and_mid_line_kills_tail() {
        let mut chat = chat_with("line one\nline two");

        chat.handle_key(ctrl('k'));
        assert_eq!(
            chat.input, "line one\nline two",
            "⌃K at end has no tail to kill"
        );
        assert!(chat.kill_ring.is_empty(), "empty kills are not recorded");

        press_left(&mut chat, 3);
        chat.handle_key(ctrl('k'));

        assert_eq!(chat.input, "line one\nline ");
        assert_eq!(chat.kill_ring.last().map(String::as_str), Some("two"));
    }

    #[test]
    fn kill_ring_is_capped() {
        let mut chat = chat_with("");
        for i in 0..(KILL_RING_CAP + 3) {
            chat.input = format!("kill {i}");
            chat.handle_key(ctrl('u'));
        }
        assert_eq!(chat.kill_ring.len(), KILL_RING_CAP);
        // Newest survives; oldest was dropped from the front.
        assert_eq!(
            chat.kill_ring.last().map(String::as_str),
            Some(&format!("kill {}", KILL_RING_CAP + 2)[..])
        );
    }

    #[test]
    fn ctrl_y_precedence_permission_beats_yank() {
        let mut chat = chat_with("yankable");
        chat.handle_key(ctrl('u')); // ring = ["yankable"], composer empty
        let pid = PermissionId::new_v4();
        chat.update(&asks(pid, json!({})));
        read(&mut chat, 80, 24);
        // Permission pending → ⌃Y allows, does NOT yank.
        assert_eq!(press(&mut chat, 'y'), Some(pid));
        assert_eq!(
            chat.input, "",
            "yank must not fire while a permission is pending"
        );
        // Resolve the permission; now ⌃Y yanks.
        chat.update(&perm_envelope(
            pid,
            OceanEvent::PermissionDecision {
                allowed: true,
                reason: None,
                device: None,
            },
        ));
        chat.handle_key(ctrl('y'));
        assert_eq!(chat.input, "yankable");
    }

    // ── unknown-command feedback ────────────────────────────────────────────

    #[test]
    fn unknown_command_does_not_submit_as_prompt() {
        let mut chat = chat_with("/notacommand");
        let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        // Must be a Status, not SubmittedPrompt.
        assert!(
            matches!(&act, Some(Action::Status(s)) if s.contains("unknown command /notacommand")),
            "expected Status with 'unknown command', got {act:?}"
        );
        // No user turn was pushed to the transcript.
        assert!(
            !chat.turns.iter().any(|t| matches!(t, Turn::User(_))),
            "unknown command must not create a user turn"
        );
    }
    #[test]
    fn unknown_command_near_match_suggests_correction() {
        // "/provder xyz" — whitespace closes the palette, so Enter reaches the
        // unknown-command branch instead of palette-run. The near-match path
        // only fires for the `/cmd args` form, not single-token palette use.
        let mut chat = chat_with("/provder xyz");
        let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(&act, Some(Action::Status(s)) if s.contains("did you mean /providers")),
            "fuzzy near-match should suggest /providers, got {act:?}"
        );
        // Also surfaced in the transcript as an Assistant block.
        assert!(
            chat.turns
                .iter()
                .any(|t| { matches!(t, Turn::Notice(s) if s.contains("did you mean /providers")) }),
            "near-match hint should appear in transcript"
        );
    }
    #[test]
    fn path_like_slash_still_submits_as_prompt() {
        // "/etc/passwd hi" — looks like a path (has a second slash), not a
        // command name. Must fall through to normal chat submission.
        let mut chat = chat_with("/etc/passwd hi");
        let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(&act, Some(Action::SubmitPrompt { prompt, .. }) if prompt == "/etc/passwd hi"),
            "path-like slash input must submit as prompt, got {act:?}"
        );
    }

    #[test]
    fn slash_known_command_still_works() {
        // Regression: /help must still work as before.
        let mut chat = chat_with("/help");
        let act = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        // /help pushes to transcript, returns None (not a Status or Submit).
        assert!(
            act.is_none(),
            "/help should return None after pushing output, got {act:?}"
        );
        assert!(
            chat.turns
                .iter()
                .any(|t| matches!(t, Turn::Notice(s) if s.contains("/quit"))),
            "/help should list commands in transcript"
        );
    }

    // ── wants_tab ────────────────────────────────────────────────────────────

    #[test]
    fn wants_tab_true_when_palette_open() {
        let chat = chat_with("/mod");
        assert!(
            chat.wants_tab(),
            "palette is open, Tab should route to chat"
        );
    }

    /// With nothing to complete, Tab must fall through to focus cycling
    /// instead of being claimed and dropped.
    #[test]
    fn wants_tab_false_when_no_command_matches() {
        assert!(!chat_with("/zz").wants_tab());
        assert!(chat_with("/mo").wants_tab());
    }

    #[test]
    fn wants_tab_false_when_palette_closed() {
        let chat = chat_with("hello");
        assert!(!chat.wants_tab(), "no palette, Tab should cycle focus");
    }

    #[test]
    fn wants_tab_true_when_mention_picker_open() {
        let chat = chat_with("read @src/main.rs");
        assert!(
            chat.wants_tab(),
            "mention picker is open, Tab should route to chat"
        );
    }

    #[test]
    fn wants_tab_false_when_slash_has_whitespace() {
        // "/model gpt" — palette closed (space typed), Tab should cycle focus.
        let chat = chat_with("/model gpt");
        assert!(!chat.wants_tab());
    }

    #[test]
    fn welcome_empty_state_disappears_after_first_transcript_turn() {
        let mut chat = ChatComponent {
            welcome_provider_line: Some("provider sentinel".into()),
            ..Default::default()
        };

        let empty = render_chat_to_string(&mut chat, 80, 24);
        assert!(
            !empty.contains("OCEAN"),
            "welcome must not render product branding"
        );
        assert!(
            !empty.contains('⏎') && !empty.contains('⌃') && !empty.contains("/login"),
            "welcome must not print instruction hints, got: {empty:?}"
        );
        assert!(
            empty.contains("provider sentinel"),
            "empty transcript should show the provider status line"
        );

        chat.turns.push(Turn::User("hello ocean".into()));
        let filled = render_chat_to_string(&mut chat, 80, 24);

        assert!(
            filled.contains("hello ocean"),
            "existing transcript should render the user turn"
        );
        assert!(
            !filled.contains("provider sentinel"),
            "welcome provider line must not appear once transcript is non-empty"
        );
    }

    #[test]
    fn welcome_without_condition_renders_nothing() {
        let mut chat = ChatComponent::default();
        let empty = render_chat_to_string(&mut chat, 80, 24);
        assert!(
            !empty.contains("OCEAN") && !empty.contains('⏎') && !empty.contains("/help"),
            "a bare empty chat renders no branding or hints, got: {empty:?}"
        );
    }

    #[test]
    fn live_thinking_marker_has_no_char_count() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.turns.push(Turn::Thinking("abcdef".into()));
        let screen = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            screen.contains("thinking"),
            "live-tail thinking marker renders"
        );
        assert!(!screen.contains("chars"), "no character counters");
    }

    #[test]
    fn footer_is_blank_when_idle_streaming_or_scrolled() {
        let mut chat = ChatComponent::default();
        chat.turns.push(Turn::User("hi".into()));
        let idle = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            !idle.contains('⏎') && !idle.contains("commands"),
            "idle footer carries no key legend, got: {idle:?}"
        );
        chat.busy = true;
        let busy = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            busy.contains("ctrl+enter interrupt & send"),
            "busy footer shows the interrupt-and-send hint, got: {busy:?}"
        );
        assert!(
            !busy.contains("streaming") && !busy.contains("lines back"),
            "activity belongs to the bottom status row, not the chat footer"
        );
        chat.busy = false;
        // Detached from the live tail: still blank — no scroll counter either.
        for i in 0..30 {
            chat.turns.push(Turn::User(format!("turn {i}")));
        }
        chat.scroll_back = 5;
        let scrolled = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            chat.scroll_back > 0,
            "test premise: the view really is scrolled back"
        );
        assert!(
            !scrolled.contains("lines back") && !scrolled.contains("PgDn"),
            "scrolled footer prints no counter or key hint, got: {scrolled:?}"
        );
    }

    // ── activity accessor: busy/tool-derived, never stale ──────────────────

    #[test]
    fn activity_is_none_when_idle_even_with_stale_running_marker() {
        let mut chat = ChatComponent::default();
        assert_eq!(chat.activity(), None);
        // A Running marker left behind by an aborted turn must not leak once
        // busy clears (TurnFinished does not rewrite tool statuses).
        let id = add_tool(&mut chat, "bash", "");
        if let Some(Turn::Tool { status, .. }) = chat.tool_by_id(&id) {
            *status = ToolStatus::Running;
        }
        chat.busy = false;
        assert_eq!(chat.activity(), None, "idle chat reports no activity");
    }

    // ── retry visibility ───────────────────────────────────────────────────
    //
    // The bug these cover: a degraded link made the daemon burn its whole retry
    // budget while the status row showed a bare "working", which is
    // indistinguishable from a hung agent.

    fn provider_retrying(attempt: u32, max_attempts: u32, reason: &str) -> Action {
        Action::AgentEvent(Box::new(AgentTurnEvent::ProviderRetrying {
            session_id: AgentSessionId(Uuid::nil()),
            turn_id: AgentTurnId(Uuid::nil()),
            attempt,
            max_attempts,
            delay_ms: 800,
            reason: reason.to_string(),
            scope: "request".into(),
        }))
    }

    fn text_delta(delta: &str) -> Action {
        Action::AgentEvent(Box::new(AgentTurnEvent::AssistantTextDelta {
            session_id: AgentSessionId(Uuid::nil()),
            turn_id: AgentTurnId(Uuid::nil()),
            delta: delta.to_string(),
        }))
    }

    #[test]
    fn a_hook_that_stopped_something_gets_one_line_beside_the_reply() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&text_delta("Before."));
        chat.update(&Action::AgentEvent(Box::new(AgentTurnEvent::HookRan {
            session_id: AgentSessionId(Uuid::nil()),
            turn_id: AgentTurnId(Uuid::nil()),
            hook: "block-rm".into(),
            event: "PreToolUse".into(),
            result: "blocked".into(),
            message: "Hook `block-rm` stopped\nBash".into(),
        })));
        chat.update(&text_delta("After."));

        let [Turn::Assistant(before), Turn::Notice(line), Turn::Assistant(after)] = &chat.turns[..]
        else {
            panic!("the line stands between two parts of the reply");
        };
        assert_eq!((&**before, &**after), ("Before.", "After."));
        assert!(line.starts_with("Hook `block-rm` stopped"), "{line}");
        assert!(!line.contains('\n'), "{line}");
    }

    #[test]
    fn retrying_replaces_the_bare_working_activity_with_the_reason() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        assert_eq!(chat.activity(), Some("working"));

        chat.update(&provider_retrying(2, 8, "connection failed"));

        assert_eq!(
            chat.activity(),
            Some("reconnecting 2/8 — connection failed"),
            "a stalled turn must say why it is stalled"
        );
    }

    #[test]
    fn retry_status_outranks_a_running_tool() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        let id = add_tool(&mut chat, "bash", "");
        if let Some(Turn::Tool { status, .. }) = chat.tool_by_id(&id) {
            *status = ToolStatus::Running;
        }
        assert_eq!(chat.activity(), Some("bash"));

        chat.update(&provider_retrying(1, 8, "rate limited"));
        assert_eq!(
            chat.activity(),
            Some("reconnecting 1/8 — rate limited"),
            "the reconnect explains the stall; the tool name does not"
        );
    }

    #[test]
    fn streamed_output_clears_the_retry_status() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&provider_retrying(3, 8, "connection failed"));
        assert!(chat.activity().unwrap().starts_with("reconnecting"));

        chat.update(&text_delta("hello"));

        assert_eq!(
            chat.activity(),
            Some("working"),
            "output means the reconnect succeeded — the notice must not persist"
        );
    }

    #[test]
    fn retry_status_does_not_outlive_its_turn() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&provider_retrying(4, 8, "server error"));
        chat.update(&turn_finished(AgentTurnStatus::Completed, None));
        assert_eq!(chat.activity(), None, "turn over, activity gone");

        // A later healthy turn must not inherit the previous turn's reconnect.
        chat.update(&Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            session_id: AgentSessionId(Uuid::nil()),
            turn_id: AgentTurnId(Uuid::nil()),
            model: None,
        })));
        assert_eq!(chat.activity(), Some("working"));
    }

    // ── local-model queue visibility ───────────────────────────────────────

    fn provider_waiting(phase: &str, elapsed_s: u64, ahead: Option<&str>) -> Action {
        Action::AgentEvent(Box::new(AgentTurnEvent::ProviderWaiting {
            session_id: AgentSessionId(Uuid::nil()),
            turn_id: AgentTurnId(Uuid::nil()),
            phase: phase.to_string(),
            elapsed_s,
            ahead: ahead.map(str::to_string),
        }))
    }

    #[test]
    fn waiting_names_the_phase_elapsed_time_and_queue_bucket() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&provider_waiting("gate", 30, Some("several")));
        assert_eq!(
            chat.activity(),
            Some("waiting for local model (gate, 30s, ahead: several)")
        );

        chat.update(&provider_waiting("first_token", 4, None));
        assert_eq!(
            chat.activity(),
            Some("waiting for local model (first_token, 4s)"),
            "an unknown queue omits the bucket rather than inventing one"
        );

        chat.update(&provider_waiting("folder", 19, None));
        assert_eq!(
            chat.activity(),
            Some("the disk with this folder does not answer (19s)")
        );
        // The model can think for a long time before it says anything.
        chat.update(&provider_waiting("over", 21, None));
        assert_eq!(chat.activity(), Some("working"));
    }

    #[test]
    fn waiting_is_status_only_and_pushes_no_transcript_cards() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        let before = chat.turns.len();
        for elapsed in 1..=10 {
            chat.update(&provider_waiting("gate", elapsed, Some("0")));
        }
        assert_eq!(chat.turns.len(), before);
    }

    #[test]
    fn a_reconnect_outranks_the_queue_wait() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&provider_waiting("gate", 12, None));
        chat.update(&provider_retrying(1, 8, "connection failed"));
        assert_eq!(
            chat.activity(),
            Some("reconnecting 1/8 — connection failed")
        );
    }

    #[test]
    fn first_token_clears_the_waiting_status() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&provider_waiting("first_token", 6, Some("1")));
        assert!(chat
            .activity()
            .unwrap()
            .starts_with("waiting for local model"));

        chat.update(&text_delta("hello"));

        assert_eq!(chat.activity(), Some("working"));
    }

    #[test]
    fn a_tool_call_clears_the_waiting_status() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&provider_waiting("first_token", 6, None));
        chat.update(&Action::AgentEvent(Box::new(
            AgentTurnEvent::ToolCallStarted {
                session_id: AgentSessionId(Uuid::nil()),
                turn_id: AgentTurnId(Uuid::nil()),
                call: ocean_agent_sdk::ToolCall {
                    id: ocean_agent_sdk::ToolCallId::new_v4(),
                    name: "bash".to_string(),
                    args_json: serde_json::Value::Null,
                },
                started_at_ms: None,
            },
        )));
        assert!(!chat
            .activity()
            .unwrap()
            .starts_with("waiting for local model"));
    }

    #[test]
    fn waiting_status_clears_at_turn_start_and_turn_end() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&provider_waiting("gate", 12, None));
        // A fresh turn must not inherit the previous turn's queue wait.
        chat.update(&Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            session_id: AgentSessionId(Uuid::nil()),
            turn_id: AgentTurnId(Uuid::nil()),
            model: None,
        })));
        assert_eq!(chat.activity(), Some("working"));

        chat.update(&provider_waiting("first_token", 9, None));
        chat.update(&turn_finished(AgentTurnStatus::Completed, None));
        assert_eq!(chat.activity(), None, "turn over, queue wait gone");
    }

    #[test]
    fn a_native_run_says_how_many_steps_it_took_so_far() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        let begins = |turn| {
            Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
                session_id: AgentSessionId(Uuid::nil()),
                turn_id: AgentTurnId(Uuid::from_u128(turn)),
                model: None,
            }))
        };
        let calls = |chat: &mut ChatComponent, name: &str| {
            chat.update(&Action::AgentEvent(Box::new(
                AgentTurnEvent::ToolCallStarted {
                    session_id: AgentSessionId(Uuid::nil()),
                    turn_id: AgentTurnId(Uuid::nil()),
                    call: ocean_agent_sdk::ToolCall {
                        id: ocean_agent_sdk::ToolCallId::new_v4(),
                        name: name.to_string(),
                        args_json: serde_json::Value::Null,
                    },
                    started_at_ms: None,
                },
            )));
        };
        // This chat was opened in the middle of a run: nobody knows the count.
        calls(&mut chat, "native_grok::read_file");
        assert_eq!(chat.activity(), Some("native_grok::read_file"));

        chat.update(&begins(1));
        calls(&mut chat, "native_grok::read_file");
        assert_eq!(chat.activity(), Some("1 step so far"));
        chat.update(&begins(1));
        for _ in 0..81 {
            calls(&mut chat, "native_grok::read_file");
        }
        assert_eq!(chat.activity(), Some("82 steps so far"));
        chat.update(&provider_retrying(1, 8, "rate limited"));
        assert!(chat.activity().unwrap().starts_with("reconnecting"));

        chat.update(&begins(2));
        calls(&mut chat, "bash");
        assert_eq!(chat.activity(), Some("bash"));
    }

    #[test]
    fn retrying_does_not_push_transcript_cards() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        let before = chat.turns.len();
        for attempt in 1..=8 {
            chat.update(&provider_retrying(attempt, 8, "connection failed"));
        }
        assert_eq!(
            chat.turns.len(),
            before,
            "retries are transient status; a full budget must not bury the \
             transcript in eight notice cards"
        );
    }

    #[test]
    fn activity_names_newest_running_tool_then_falls_back_to_working() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        assert_eq!(chat.activity(), Some("working"), "busy with no tool yet");
        chat.turns.push(ok_tool("read", ""));
        let id = add_tool(&mut chat, "bash", "");
        if let Some(Turn::Tool { status, .. }) = chat.tool_by_id(&id) {
            *status = ToolStatus::Running;
        }
        assert_eq!(chat.activity(), Some("bash"), "newest running tool wins");
        if let Some(Turn::Tool { status, .. }) = chat.tool_by_id(&id) {
            *status = ToolStatus::Ok;
        }
        assert_eq!(
            chat.activity(),
            Some("working"),
            "finished tool falls back to working while the turn streams"
        );
        chat.update(&turn_finished(AgentTurnStatus::Completed, None));
        assert_eq!(chat.activity(), None, "turn completion clears activity");
    }

    #[test]
    fn finished_turn_exposes_only_the_authoritative_provider_footprint() {
        let mut chat = ChatComponent::default();
        let mut action = turn_finished(AgentTurnStatus::Completed, None);
        if let Action::AgentEvent(event) = &mut action {
            if let AgentTurnEvent::TurnFinished { total_tokens, .. } = event.as_mut() {
                *total_tokens = Some(862);
            }
        }
        chat.update(&action);
        assert_eq!(chat.provider_footprint(), Some(862));
    }

    #[test]
    fn replacing_or_clearing_a_session_resets_provider_footprint() {
        let mut chat = ChatComponent::default();
        let mut action = turn_finished(AgentTurnStatus::Completed, None);
        if let Action::AgentEvent(event) = &mut action {
            if let AgentTurnEvent::TurnFinished { total_tokens, .. } = event.as_mut() {
                *total_tokens = Some(862);
            }
        }
        chat.update(&action);
        assert_eq!(chat.provider_footprint(), Some(862));

        chat.load_history(Vec::new());
        assert_eq!(chat.provider_footprint(), None);

        chat.update(&action);
        assert_eq!(chat.provider_footprint(), Some(862));
        chat.clear_for_new_session();
        assert_eq!(chat.provider_footprint(), None);
    }

    // ── turn-terminal paths ──────────────────────────────────────────────────

    pub(super) fn turn_finished(status: AgentTurnStatus, error: Option<&str>) -> Action {
        turn_finished_for(AgentTurnId(Uuid::nil()), status, error)
    }

    fn turn_finished_for(
        turn_id: AgentTurnId,
        status: AgentTurnStatus,
        error: Option<&str>,
    ) -> Action {
        Action::AgentEvent(Box::new(AgentTurnEvent::TurnFinished {
            session_id: AgentSessionId(Uuid::nil()),
            turn_id,
            status,
            error: error.map(|s| s.to_string()),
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

    #[test]
    fn finish_before_ack_clears_only_the_matching_tagged_submission() {
        let mut chat = ChatComponent {
            input: "race".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected tagged submission");
        };
        let old_turn = AgentTurnId(Uuid::from_u128(801));
        let accepted_turn = AgentTurnId(Uuid::from_u128(802));

        chat.update(&turn_finished_for(
            old_turn,
            AgentTurnStatus::Completed,
            None,
        ));
        chat.update(&Action::TurnAccepted {
            submission_id,
            turn_id: accepted_turn,
        });
        assert!(
            chat.has_pending_submission(submission_id),
            "an older turn finishing before ack must not clear the new submission"
        );

        chat.update(&turn_finished_for(
            accepted_turn,
            AgentTurnStatus::Completed,
            None,
        ));
        assert!(!chat.has_pending_turn_submission());

        let mut fast = ChatComponent {
            input: "fast".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            fast.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected fast submission");
        };
        let fast_turn = AgentTurnId(Uuid::from_u128(803));
        fast.update(&turn_finished_for(
            fast_turn,
            AgentTurnStatus::Completed,
            None,
        ));
        fast.update(&Action::TurnAccepted {
            submission_id,
            turn_id: fast_turn,
        });
        assert!(
            !fast.has_pending_turn_submission(),
            "the matching finish queued before ack must resolve the tag"
        );
    }

    #[test]
    fn turn_finished_with_error_pushes_error_notice_and_clears_busy() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&turn_finished(
            ocean_agent_sdk::AgentTurnStatus::Failed,
            Some("HTTP 401 Unauthorized"),
        ));
        assert!(!chat.busy, "busy must be cleared on TurnFinished");
        assert!(
            chat.turns
                .iter()
                .any(|t| matches!(t, Turn::ErrorNotice { note } if note.contains("turn failed"))),
            "failed turn with error should push an ErrorNotice"
        );
    }

    #[test]
    fn turn_finished_provider_transport_error_is_definitive_and_preserves_progress() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };

        chat.update(&turn_finished(
            ocean_agent_sdk::AgentTurnStatus::Failed,
            Some(
                "provider error: error sending request for url (https://api.anthropic.com/v1/messages)",
            ),
        ));

        assert!(!chat.busy, "terminal failed event must clear busy");
        let notice = chat.turns.iter().find_map(|t| match t {
            Turn::ErrorNotice { note } => Some(note.as_str()),
            _ => None,
        });
        assert!(
            matches!(notice, Some(note) if note.contains("provider connection failed") && note.contains("completed tool results remain saved")),
            "authoritative provider failure should be definitive and preserve progress, got {notice:?}"
        );
        assert!(
            matches!(notice, Some(note) if !note.contains("unknown") && !note.contains("before confirmation")),
            "authoritative TurnFinished must never claim an unknown outcome, got {notice:?}"
        );
    }

    #[test]
    fn turn_finished_provider_auth_error_uses_login_recovery_notice() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };

        chat.update(&turn_finished(
            ocean_agent_sdk::AgentTurnStatus::Failed,
            Some("{\"error\":{\"message\":\"token_invalidated\"}}"),
        ));

        assert!(!chat.busy, "terminal failed event must clear busy");
        let notice = chat.turns.iter().find_map(|t| match t {
            Turn::ErrorNotice { note } => Some(note.as_str()),
            _ => None,
        });
        assert!(
            matches!(notice, Some(note) if note.contains("run /login to reconnect")),
            "provider credential failures should render /login recovery guidance, got {notice:?}"
        );
        assert!(
            !chat.turns.iter().any(|t| matches!(t, Turn::Advisor { .. })),
            "turn-terminal failures should render as ErrorNotice, not advisor cards"
        );
    }

    #[test]
    fn turn_finished_failed_no_error_renders_fallback() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&turn_finished(
            ocean_agent_sdk::AgentTurnStatus::Failed,
            None,
        ));
        assert!(!chat.busy);
        assert!(
            chat.turns.iter().any(
                |t| matches!(t, Turn::ErrorNotice { note } if note.contains("no error detail"))
            ),
            "failed turn without error should push ErrorNotice"
        );
    }

    #[test]
    fn turn_finished_cancelled_pushes_quiet_interrupted_marker() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&turn_finished(
            ocean_agent_sdk::AgentTurnStatus::Cancelled,
            Some("agent canceled"),
        ));
        assert!(!chat.busy);
        assert!(chat
            .turns
            .iter()
            .any(|turn| matches!(turn, Turn::Interrupted)));
        assert!(
            !chat
                .turns
                .iter()
                .any(|turn| matches!(turn, Turn::ErrorNotice { .. })),
            "operator cancellation is control flow, not a failure"
        );
    }

    #[test]
    fn turn_finished_completed_clears_busy_without_notice() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&turn_finished(
            ocean_agent_sdk::AgentTurnStatus::Completed,
            None,
        ));
        assert!(!chat.busy);
        assert!(
            !chat
                .turns
                .iter()
                .any(|t| matches!(t, Turn::Advisor { .. } | Turn::ErrorNotice { .. })),
            "successful turns should push neither advisor nor error notice"
        );
    }

    // ── SSE reconnect does not clear busy ────────────────────────────────────

    #[test]
    fn stream_reconnect_does_not_clear_busy() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&Action::Status("stream reconnected".into()));
        assert!(
            chat.busy,
            "reconnect must not clear busy — only terminal events do"
        );
        assert!(chat.turns.is_empty(), "reconnect must not push turns");
    }

    #[test]
    fn stream_reconnecting_during_busy_does_not_clear_busy() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&Action::Status("stream reconnecting…".into()));
        assert!(chat.busy, "reconnecting must not clear busy");
        assert!(chat.turns.is_empty(), "reconnecting must not push turns");
    }

    // ── sanitize_line at error-notice boundary ───────────────────────────────

    #[test]
    fn sanitize_line_strips_control_chars() {
        let input = "hello\x1b[31mworld\x07\t tab\r\nnew";
        let got = sanitize_line(input);
        assert!(!got.contains('\x1b'), "ESC stripped");
        assert!(!got.contains('\x07'), "BEL stripped");
        assert!(!got.contains('\r'), "CR stripped");
        assert!(!got.contains('\n'), "LF stripped");
        assert!(got.contains("    "), "tab expanded to spaces");
        assert!(got.contains("hello"), "normal chars preserved");
        assert!(got.contains("world"), "normal chars preserved");
        assert!(got.contains(" tab"), "normal chars preserved");
        assert!(got.contains("new"), "normal chars preserved");
    }

    // ── bracketed paste into the composer ─────────────────────────────────

    #[test]
    fn paste_inserts_multiline_without_submitting() {
        let mut chat = ChatComponent::default();
        let act = chat.handle_event(&crossterm::event::Event::Paste(
            "one\ntwo\r\nthree".to_string(),
        ));
        assert!(act.is_none(), "paste must never submit");
        assert_eq!(chat.input, "one\ntwo\nthree");
        assert!(!chat.busy, "paste must not mark the chat busy");
    }

    #[test]
    fn paste_strips_controls_and_expands_tabs() {
        let mut chat = ChatComponent::default();
        chat.handle_event(&crossterm::event::Event::Paste(
            "a\tb\x1b[31mc\x07".to_string(),
        ));
        assert_eq!(chat.input, "a    b[31mc");
    }

    #[test]
    fn paste_feeds_search_query_while_overlay_open() {
        let mut chat = ChatComponent::default();
        chat.handle_key(ctrl('r'));
        assert!(chat.search.is_some(), "⌃R opens the search overlay");
        chat.handle_event(&crossterm::event::Event::Paste("cargo test\n".to_string()));
        assert_eq!(
            chat.search.as_ref().map(|s| s.query.as_str()),
            Some("cargo test"),
            "paste feeds the query, newline dropped"
        );
        assert!(
            chat.input.is_empty(),
            "composer untouched while search open"
        );
    }

    // ── tool drawers: per-call expansion, sanitized bodies, hit testing ────

    fn ok_tool(name: &str, output: &str) -> Turn {
        Turn::Tool {
            id: ocean_agent_sdk::ToolCallId::new_v4(),
            name: name.to_string(),
            args_json: serde_json::Value::Null,
            output: output.to_string(),
            status: ToolStatus::Ok,
            diff: None,
            expanded: false,
            live: None,
        }
    }

    /// Push a closed ok-status tool drawer and return its call id, so tests can
    /// track per-call expansion independently.
    fn add_tool(chat: &mut ChatComponent, name: &str, output: &str) -> ToolCallId {
        let id = ocean_agent_sdk::ToolCallId::new_v4();
        chat.turns.push(Turn::Tool {
            id: id.clone(),
            name: name.to_string(),
            args_json: serde_json::Value::Null,
            output: output.to_string(),
            status: ToolStatus::Ok,
            diff: None,
            expanded: false,
            live: None,
        });
        id
    }

    /// Read one drawer's local `expanded` flag by call id.
    fn expanded_of(chat: &ChatComponent, id: &ToolCallId) -> bool {
        chat.turns
            .iter()
            .find_map(|t| match t {
                Turn::Tool {
                    id: tid, expanded, ..
                } if tid == id => Some(*expanded),
                _ => None,
            })
            .unwrap_or(false)
    }

    /// Build a left-button mouse event at an absolute screen row (crossterm
    /// 0.28 has no `MouseEvent::new`; use a struct literal).
    fn mouse_at_col(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::empty(),
        }
    }

    fn mouse_at(kind: MouseEventKind, row: u16) -> MouseEvent {
        mouse_at_col(kind, 2, row)
    }

    fn click_at(chat: &mut ChatComponent, column: u16, row: u16) -> Option<Action> {
        chat.handle_mouse(mouse_at_col(
            MouseEventKind::Down(MouseButton::Left),
            column,
            row,
        ));
        chat.handle_mouse(mouse_at_col(
            MouseEventKind::Up(MouseButton::Left),
            column,
            row,
        ))
    }

    /// Simulate a full left-click (Down then Up, no Drag) at a screen row —
    /// the toggle commits on Up, so Down alone is not a click.
    fn click_row(chat: &mut ChatComponent, row: u16) {
        chat.handle_mouse(mouse_at(MouseEventKind::Down(MouseButton::Left), row));
        chat.handle_mouse(mouse_at(MouseEventKind::Up(MouseButton::Left), row));
    }

    fn temp_workspace(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "ocean-tui-chat-link-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(root.join("docs")).unwrap();
        root
    }

    #[test]
    fn doc_link_resolution_is_workspace_bounded_and_doc_only() {
        let root = temp_workspace("resolve");
        let doc = root.join("docs/guide.md");
        let source = root.join("src.rs");
        std::fs::write(&doc, "guide").unwrap();
        std::fs::write(&source, "fn main() {}").unwrap();

        assert_eq!(
            resolve_doc_link(&root, "docs/guide.md#usage"),
            Some(doc.canonicalize().unwrap())
        );
        assert!(resolve_doc_link(&root, "https://example.com/guide.md").is_none());
        assert!(resolve_doc_link(&root, "#usage").is_none());
        assert!(resolve_doc_link(&root, "missing.md").is_none());
        assert!(resolve_doc_link(&root, "src.rs").is_none());
        assert!(resolve_doc_link(&root, "../outside.md").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn wrapped_repo_doc_link_clean_click_opens_editor_path() {
        let root = temp_workspace("click");
        let doc = root.join("docs/guide.md");
        std::fs::write(&doc, "guide").unwrap();
        let mut chat = ChatComponent::default();
        chat.set_mention_root(root.clone());
        chat.turns.push(Turn::Assistant(
            "prefix [documentation-reference-that-is-very-long](docs/guide.md) label".into(),
        ));
        let _ = render_chat_to_string(&mut chat, 34, 12);
        let hit = chat.link_hits.first().cloned().expect("visible link hit");
        assert_eq!(hit.path, doc.canonicalize().unwrap());
        assert!(chat.link_hits.iter().any(|h| h.row != hit.row));

        let action = click_at(&mut chat, hit.col_start, hit.row).expect("link action");
        assert!(matches!(action, Action::OpenFile(path) if path == doc.canonicalize().unwrap()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn doc_link_drag_does_not_open_and_scrolled_hit_map_stays_current() {
        let root = temp_workspace("drag-scroll");
        let doc = root.join("docs/guide.md");
        std::fs::write(&doc, "guide").unwrap();
        let mut chat = ChatComponent::default();
        chat.set_mention_root(root.clone());
        chat.turns.push(Turn::Assistant(format!(
            "{}\n[guide](docs/guide.md)",
            (0..24)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n")
        )));
        let _ = render_chat_to_string(&mut chat, 50, 10);
        assert!(!chat.link_hits.is_empty(), "tail link is visible");
        let hit = chat.link_hits[0].clone();
        chat.handle_mouse(mouse_at_col(
            MouseEventKind::Down(MouseButton::Left),
            hit.col_start,
            hit.row,
        ));
        chat.handle_mouse(mouse_at_col(
            MouseEventKind::Drag(MouseButton::Left),
            hit.col_start + 1,
            hit.row,
        ));
        assert!(chat
            .handle_mouse(mouse_at_col(
                MouseEventKind::Up(MouseButton::Left),
                hit.col_start + 1,
                hit.row,
            ))
            .is_none());

        chat.scroll_back = 10;
        let _ = render_chat_to_string(&mut chat, 50, 10);
        assert!(
            chat.link_hits.is_empty(),
            "off-screen link has no stale hit"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn one_line_drops_escape_bytes() {
        let s = one_line("ok \x1b[2J\x1b[H wiped", 64);
        assert!(!s.contains('\x1b'), "ESC must not reach a Span: {s:?}");
        assert!(s.contains("ok"), "printable text survives");
    }

    #[test]
    fn collapsed_summary_never_paints_control_bytes() {
        let mut chat = ChatComponent::default();
        chat.turns.push(ok_tool("bash", "done\x1b[2J\x07"));
        let screen = render_chat_to_string(&mut chat, 80, 12);
        assert!(!screen.contains('\x1b'), "collapsed summary leaked ESC");
        assert!(!screen.contains('\x07'), "collapsed summary leaked BEL");
        assert!(screen.contains("bash"), "card header renders");
    }

    #[test]
    fn consecutive_tools_collapse_into_one_expandable_group() {
        let mut chat = ChatComponent::default();
        for i in 0..6 {
            chat.turns.push(ok_tool(&format!("tool{i}"), "ok"));
        }

        let collapsed = render_chat_to_string(&mut chat, 90, 24);
        assert!(collapsed.contains("tools · 6 · 6 done"), "{collapsed:?}");
        for i in 0..6 {
            assert!(
                !collapsed.contains(&format!("tool{i}")),
                "nested drawer {i} stays hidden: {collapsed:?}"
            );
        }
        let group_hit = chat
            .drawer_hits
            .iter()
            .find(|hit| matches!(hit.target, DrawerTarget::Group(_)))
            .map(|hit| (hit.col_start, hit.row))
            .expect("group header hit");
        click_at(&mut chat, group_hit.0, group_hit.1);

        let expanded = render_chat_to_string(&mut chat, 90, 24);
        for i in 0..6 {
            assert!(
                expanded.contains(&format!("tool{i}")),
                "expanded group reveals drawer {i}: {expanded:?}"
            );
        }
        assert_eq!(
            chat.drawer_hits
                .iter()
                .filter(|hit| matches!(hit.target, DrawerTarget::Tool(_)))
                .count(),
            6
        );
    }

    #[test]
    fn visible_turns_split_groups_but_hidden_thinking_does_not() {
        let mut chat = ChatComponent::default();
        chat.turns.push(ok_tool("read", "one"));
        chat.turns.push(Turn::Thinking("hidden".into()));
        chat.turns.push(ok_tool("grep", "two"));
        chat.turns.push(Turn::Assistant("checkpoint".into()));
        chat.turns.push(ok_tool("write", "three"));
        chat.turns.push(ok_tool("bash", "four"));

        let screen = render_chat_to_string(&mut chat, 90, 24);
        assert_eq!(
            screen.matches("tools · 2 · 2 done").count(),
            2,
            "{screen:?}"
        );
        assert!(!screen.contains("read"));
        assert!(!screen.contains("bash"));
    }

    #[test]
    fn group_summary_surfaces_running_and_failed_counts() {
        let mut chat = ChatComponent::default();
        chat.turns.push(ok_tool("ok", "one"));
        let running = add_tool(&mut chat, "running", "");
        let failed = add_tool(&mut chat, "failed", "bad");
        if let Some(Turn::Tool { status, .. }) = chat.tool_by_id(&running) {
            *status = ToolStatus::Running;
        }
        if let Some(Turn::Tool { status, .. }) = chat.tool_by_id(&failed) {
            *status = ToolStatus::Err;
        }

        let screen = render_chat_to_string(&mut chat, 90, 18);
        assert!(
            screen.contains("tools · 3 · 1 failed · 1 running · 1 done"),
            "{screen:?}"
        );
        let colors = render_chat_row_colors(&mut chat, 90, 18, "tools · 3");
        assert!(
            colors.contains(&theme::GREEN),
            "done segment stays semantic"
        );
        assert!(
            colors.contains(&theme::YELLOW),
            "running segment stays semantic"
        );
        assert!(
            colors.contains(&theme::ORANGE),
            "failed segment uses quieter warning-orange"
        );
        assert!(
            !colors.contains(&theme::RED),
            "one failed tool must not leave the entire group red"
        );

        let narrow = render_chat_to_string(&mut chat, 30, 18);
        assert!(
            narrow.contains("tools · 3 · 1 failed"),
            "narrow summaries must preserve failure truth first: {narrow:?}"
        );
    }

    #[test]
    fn failed_tool_indicator_is_orange_not_persistent_red() {
        let mut chat = ChatComponent::default();
        let failed = add_tool(&mut chat, "bash", "bad");
        if let Some(Turn::Tool { status, .. }) = chat.tool_by_id(&failed) {
            *status = ToolStatus::Err;
        }

        let screen = render_chat_to_string(&mut chat, 80, 12);
        assert!(screen.contains("bash · failed"), "{screen:?}");
        let colors = render_chat_row_colors(&mut chat, 80, 12, "bash · failed");
        assert!(colors.contains(&theme::ORANGE));
        assert!(!colors.contains(&theme::RED));
    }

    #[test]
    fn alt_keys_focus_and_toggle_only_the_targeted_drawer() {
        let mut chat = ChatComponent::default();
        let alpha = add_tool(&mut chat, "alpha", "x");
        let beta = add_tool(&mut chat, "beta", "y");

        // First Alt-Down from no focus lands on the first drawer.
        chat.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT));
        assert_eq!(chat.focused_drawer, Some(alpha.clone()));

        // Alt-Space toggles ONLY the focused drawer (alpha); beta stays closed.
        chat.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::ALT));
        assert!(expanded_of(&chat, &alpha), "focused drawer opened");
        assert!(!expanded_of(&chat, &beta), "untargeted drawer untouched");

        // Alt-Enter toggles it back closed.
        chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert!(!expanded_of(&chat, &alpha), "Alt-Enter toggles back");

        // Traversal wraps end-to-end: alpha -> beta -> alpha (last wraps to
        // first), and Alt-Up from the first wraps back to the last.
        chat.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT)); // alpha -> beta
        assert_eq!(chat.focused_drawer, Some(beta.clone()));
        chat.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT)); // beta -> alpha
        assert_eq!(chat.focused_drawer, Some(alpha.clone()));
        chat.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT)); // alpha -> beta
        assert_eq!(chat.focused_drawer, Some(beta.clone()));

        // Plain Space and Enter never toggle a drawer — the composer owns them.
        let beta_was = expanded_of(&chat, &beta);
        chat.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            expanded_of(&chat, &beta),
            beta_was,
            "plain keys don't toggle"
        );
        assert_eq!(
            chat.focused_drawer,
            Some(beta.clone()),
            "focus unchanged by plain keys"
        );
    }

    #[test]
    fn collapsed_edit_drawer_hides_body_until_opened() {
        let edit_turn = |open| Turn::Tool {
            id: ocean_agent_sdk::ToolCallId::new_v4(),
            name: "edit".to_string(),
            args_json: serde_json::Value::Null,
            output: String::new(),
            status: ToolStatus::Ok,
            diff: Some(crate::shell::diff::string_rows("old_alpha\n", "new_beta\n")),
            expanded: open,
            live: None,
        };
        // Collapsed: just the header — no diff body leaks into the transcript.
        let mut closed = ChatComponent::default();
        closed.turns.push(edit_turn(false));
        let screen = render_chat_to_string(&mut closed, 90, 16);
        assert!(
            !screen.contains("new_beta"),
            "collapsed drawer hides diff body: {screen:?}"
        );
        assert!(screen.contains("edit"), "header still renders");
        // Per-call open: the bounded diff body paints.
        let mut open = ChatComponent::default();
        open.turns.push(edit_turn(true));
        let screen = render_chat_to_string(&mut open, 90, 16);
        assert!(
            screen.contains("new_beta"),
            "open drawer shows its diff rows"
        );
    }

    #[test]
    fn mouse_click_toggles_group_then_nested_drawer_after_wrap_and_scroll() {
        // A wrapped assistant block shifts the collapsed group header and later
        // its nested drawers. Every click must route to the row actually painted.
        let mut chat = ChatComponent::default();
        chat.turns.push(Turn::Assistant("word ".repeat(200)));
        let beta = add_tool(&mut chat, "beta", "out b");
        let alpha = add_tool(&mut chat, "alpha", "out a");

        let collapsed = render_chat_to_string(&mut chat, 40, 24);
        let group_row = collapsed
            .lines()
            .position(|line| line.contains("tools · 2"))
            .unwrap_or_else(|| panic!("group header painted: {collapsed:?}"))
            as u16;
        assert!(chat
            .drawer_hits
            .iter()
            .any(|hit| { hit.row == group_row && matches!(hit.target, DrawerTarget::Group(_)) }));
        click_row(&mut chat, group_row);

        let expanded = render_chat_to_string(&mut chat, 40, 24);
        let row_of = |needle: &str| -> u16 {
            expanded
                .lines()
                .position(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("{needle} header painted: {expanded:?}"))
                as u16
        };
        let alpha_row = row_of("alpha");
        let beta_row = row_of("beta");
        assert_ne!(alpha_row, beta_row);
        assert!(chat.drawer_hits.iter().any(|hit| {
            hit.row == alpha_row && matches!(&hit.target, DrawerTarget::Tool(id) if id == &alpha)
        }));
        assert!(chat.drawer_hits.iter().any(|hit| {
            hit.row == beta_row && matches!(&hit.target, DrawerTarget::Tool(id) if id == &beta)
        }));

        click_row(&mut chat, alpha_row);
        assert!(expanded_of(&chat, &alpha));
        assert!(!expanded_of(&chat, &beta));

        let shifted = render_chat_to_string(&mut chat, 40, 24);
        let beta_row2 = shifted
            .lines()
            .position(|line| line.contains("beta"))
            .unwrap_or_else(|| panic!("beta header painted after alpha opened: {shifted:?}"))
            as u16;
        click_row(&mut chat, beta_row2);
        assert!(expanded_of(&chat, &beta));
        assert!(expanded_of(&chat, &alpha));
    }

    #[test]
    fn error_notice_render_strips_terminal_control_chars() {
        let mut chat = ChatComponent::default();
        chat.turns.push(Turn::ErrorNotice {
            note: "✗ turn failed — raw\tbad\x1b[31m\rline".into(),
        });

        let screen = render_chat_to_string(&mut chat, 80, 12);

        assert!(
            !screen.contains('\t'),
            "rendered notice must not contain tabs"
        );
        assert!(
            !screen.contains('\x1b'),
            "rendered notice must not contain ESC"
        );
        assert!(
            !screen.contains('\r'),
            "rendered notice must not contain CR"
        );
        assert!(
            screen.contains("raw    bad[31mline"),
            "sanitized notice should preserve readable text and expand tabs, got: {screen:?}"
        );
    }

    // ── sanitize_line on user prompt render path ─────────────────────────

    #[test]
    fn user_prompt_render_strips_control_chars() {
        let mut chat = ChatComponent::default();
        chat.turns
            .push(Turn::User("hey\x1b[31mthere\tbad\rline".into()));

        let screen = render_chat_to_string(&mut chat, 80, 12);

        assert!(!screen.contains('\t'), "user prompt must not contain tabs");
        assert!(!screen.contains('\x1b'), "user prompt must not contain ESC");
        assert!(!screen.contains('\r'), "user prompt must not contain CR");
        assert!(
            screen.contains("hey[31mthere    badline"),
            "sanitized user prompt should preserve readable text, got: {screen:?}"
        );
    }

    // ── TurnSendFailed prefix ────────────────────────────────────────────

    #[test]
    fn turn_send_failed_connect_uses_daemon_prefix() {
        let mut chat = ChatComponent {
            input: "hi".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected tagged submission");
        };
        chat.update(&Action::InterruptTurn);
        chat.update(&Action::TurnSendFailed {
            submission_id,
            prompt: "hi".into(),
            err: "tcp connect error: Connection refused (os error 61)".into(),
        });
        assert_eq!(chat.turns.len(), 1, "should push one Assistant turn");
        let Turn::Notice(msg) = &chat.turns[0] else {
            panic!("expected Assistant turn");
        };
        assert!(
            msg.contains("couldn't reach the daemon"),
            "connect error should use daemon prefix, got: {msg}"
        );
        assert_eq!(chat.input, "hi");
        assert!(matches!(
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "hi"
        ));
    }

    #[test]
    fn turn_send_failed_non_connect_uses_neutral_prefix() {
        let mut chat = ChatComponent {
            input: "hi".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected tagged submission");
        };
        chat.update(&Action::TurnSendFailed {
            submission_id,
            prompt: "hi".into(),
            err: "turn: HTTP 401 Unauthorized".into(),
        });
        assert_eq!(chat.turns.len(), 1, "should push one Assistant turn");
        let Turn::Notice(msg) = &chat.turns[0] else {
            panic!("expected Assistant turn");
        };
        assert!(
            msg.contains("turn could not start"),
            "non-connect error should use neutral prefix, got: {msg}"
        );
        assert!(
            !msg.contains("couldn't reach the daemon"),
            "non-connect error must not use daemon prefix, got: {msg}"
        );
    }

    #[test]
    fn busy_rejection_rolls_back_only_tagged_echo_and_latches_composer() {
        let mut chat = ChatComponent {
            input: "do not duplicate me".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected tagged submission");
        };
        chat.turns
            .push(Turn::Assistant("older turn kept streaming".into()));
        // The old turn may finish before its competing HTTP 409 reaches the
        // UI. The later rejection must re-latch rather than getting stuck idle.
        chat.update(&turn_finished(AgentTurnStatus::Completed, None));
        assert!(
            chat.is_busy(),
            "a nonmatching finish must not unlock a pending submission"
        );

        chat.update(&Action::TurnSessionBusy {
            submission_id,
            session_id: AgentSessionId(uuid::Uuid::new_v4()),
            binding_generation: 7,
            prompt: "do not duplicate me".into(),
        });

        assert!(chat.is_busy(), "busy rejection must keep Enter latched");
        assert!(chat.input.is_empty(), "the preserved root moved into FIFO");
        assert_eq!(
            chat.turns
                .iter()
                .filter(|turn| matches!(turn, Turn::User(text) if text == "do not duplicate me"))
                .count(),
            0,
            "the rejected optimistic echo must be removed even after stream events"
        );
        let rendered = chat
            .turns
            .iter()
            .filter_map(|turn| match turn {
                Turn::Assistant(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(rendered, "older turn kept streaming");
        assert!(!rendered.contains("409"));
        assert!(!rendered.contains("http://"));
        assert_eq!(
            chat.queued_prompts.front().map(String::as_str),
            Some("do not duplicate me")
        );
        assert!(chat
            .turns
            .iter()
            .any(|turn| matches!(turn, Turn::Queued(text) if text == "do not duplicate me")));
    }

    #[test]
    fn busy_enter_route_maps_plain_enter_to_steer_and_alt_enter_or_tab_to_queue() {
        assert_eq!(
            busy_enter_route(KeyCode::Enter, KeyModifiers::NONE),
            BusyEnterRoute::Steer
        );
        assert_eq!(
            busy_enter_route(KeyCode::Enter, KeyModifiers::SHIFT),
            BusyEnterRoute::Steer
        );
        assert_eq!(
            busy_enter_route(KeyCode::Enter, KeyModifiers::ALT),
            BusyEnterRoute::Queue
        );
        assert_eq!(
            busy_enter_route(KeyCode::Enter, KeyModifiers::ALT | KeyModifiers::SHIFT),
            BusyEnterRoute::Queue
        );
        assert_eq!(
            busy_enter_route(KeyCode::Tab, KeyModifiers::NONE),
            BusyEnterRoute::Queue
        );
        assert_eq!(
            busy_enter_route(KeyCode::Tab, KeyModifiers::ALT),
            BusyEnterRoute::Queue
        );
    }

    #[test]
    fn busy_enter_emits_steer_while_alt_enter_and_tab_queue() {
        // Idle Enter behavior is unchanged.
        let mut idle = ChatComponent {
            input: "normal turn".into(),
            ..Default::default()
        };
        assert!(!idle.wants_tab());
        assert!(matches!(
            idle.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "normal turn"
        ));

        // While busy, plain Enter emits Action::Steer without touching queued_prompts.
        let mut chat = ChatComponent {
            input: "focus on tests".into(),
            busy: true,
            ..Default::default()
        };
        assert!(chat.wants_tab());
        let steer = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            steer,
            Some(Action::Steer { text }) if text == "focus on tests"
        ));
        assert!(chat.input.is_empty());
        assert!(chat.queued_prompts.is_empty());
        assert!(!chat.wants_tab());

        // Alt+Enter while busy queues even when a tool drawer is focused.
        let alpha = add_tool(&mut chat, "alpha", "x");
        chat.focused_drawer = Some(alpha.clone());
        chat.input = "queued via alt enter".into();
        let queued_alt = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert!(matches!(
            queued_alt,
            Some(Action::Status(message)) if message.contains("1 waiting")
        ));
        assert!(
            !expanded_of(&chat, &alpha),
            "Alt+Enter queued instead of toggling drawer"
        );

        // Tab while busy with non-empty text also queues.
        chat.input = "queued via tab".into();
        assert!(chat.wants_tab());
        let queued_tab = chat.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(matches!(
            queued_tab,
            Some(Action::Status(message)) if message.contains("2 waiting")
        ));
        assert_eq!(
            chat.queued_prompts
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["queued via alt enter", "queued via tab"]
        );
    }

    #[test]
    fn steer_outcome_maps_classified_daemon_responses() {
        use crate::shell::client::classify_steer_response;
        use reqwest::StatusCode;

        let outcome = |status, body: &str| steer_outcome(&classify_steer_response(status, body));
        assert_eq!(
            outcome(StatusCode::ACCEPTED, r#"{"steer_id":"st-1"}"#),
            SteerOutcome::Pending {
                steer_id: "st-1".into()
            }
        );
        // Steering unavailable for this turn: fall back to the follow-up queue.
        assert_eq!(outcome(StatusCode::NOT_FOUND, ""), SteerOutcome::Queue);
        assert_eq!(
            outcome(StatusCode::CONFLICT, r#"{"error":"no_active_turn"}"#),
            SteerOutcome::Queue
        );
        assert_eq!(
            outcome(
                StatusCode::TOO_MANY_REQUESTS,
                r#"{"error":"steering_full"}"#
            ),
            SteerOutcome::Queue
        );
        assert_eq!(outcome(StatusCode::ACCEPTED, "{}"), SteerOutcome::Queue);
        assert_eq!(
            steer_outcome(&Err(SteerError::Transport)),
            SteerOutcome::Queue
        );
        // The daemon refused the text itself: the operator gets it back.
        assert_eq!(
            outcome(StatusCode::PAYLOAD_TOO_LARGE, ""),
            SteerOutcome::KeepInComposer
        );
        assert_eq!(
            outcome(StatusCode::BAD_REQUEST, r#"{"error":"empty"}"#),
            SteerOutcome::KeepInComposer
        );
    }

    #[test]
    fn steer_accepted_adds_pending_steering_line_keyed_by_steer_id() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.turns.push(Turn::User("root".into()));
        let gen = chat.steer_turn_generation();
        let (status, submit) =
            chat.apply_steer_result("focus on tests".into(), &Ok("st-7".into()), gen);
        assert_eq!(status, "steering sent");
        assert!(submit.is_none());
        assert!(chat.queued_prompts.is_empty());
        assert!(matches!(
            chat.turns.last(),
            Some(Turn::Steer { steer_id, text, pending: true })
                if steer_id == "st-7" && text == "focus on tests"
        ));
        let rendered = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            rendered.contains("steering: focus on tests"),
            "steer line must render, got: {rendered:?}"
        );
    }

    fn steering_delivered(steer_id: &str) -> Action {
        Action::AgentEvent(Box::new(AgentTurnEvent::SteeringDelivered {
            session_id: AgentSessionId(Uuid::nil()),
            turn_id: AgentTurnId(Uuid::nil()),
            steer_id: steer_id.into(),
            text: "focus on tests".into(),
        }))
    }

    #[test]
    fn steering_delivered_flips_matching_pending_line_and_ignores_unknown_ids() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        let gen = chat.steer_turn_generation();
        chat.apply_steer_result("one".into(), &Ok("st-1".into()), gen);
        chat.apply_steer_result("two".into(), &Ok("st-2".into()), gen);

        // An unknown id adds one delivered line and leaves existing rows alone.
        chat.update(&steering_delivered("st-unknown"));
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![
                ("st-1".into(), true),
                ("st-2".into(), true),
                ("st-unknown".into(), false)
            ]
        );

        chat.update(&steering_delivered("st-2"));
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![
                ("st-1".into(), true),
                ("st-2".into(), false),
                ("st-unknown".into(), false)
            ]
        );
        let rendered = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            rendered.contains("steering: one  · pending"),
            "got: {rendered:?}"
        );
        assert!(rendered.contains("steering: two"), "got: {rendered:?}");
        assert!(
            !rendered.contains("steering: two  · pending"),
            "got: {rendered:?}"
        );
    }

    #[test]
    fn steering_delivered_turn_end_settles_still_pending_steers() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        let gen = chat.steer_turn_generation();
        chat.apply_steer_result("one".into(), &Ok("st-1".into()), gen);
        chat.update(&turn_finished(AgentTurnStatus::Completed, None));
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![("st-1".into(), false)]
        );
        let rendered = render_chat_to_string(&mut chat, 80, 12);
        assert!(rendered.contains("steering: one"), "got: {rendered:?}");
        assert!(
            !rendered.contains("steering: one  · pending"),
            "got: {rendered:?}"
        );
    }

    #[test]
    fn steering_delivered_before_acceptance_reconciles_to_delivered() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        let gen = chat.steer_turn_generation();
        // Delivery event reaches chat before the steer HTTP response.
        chat.update(&steering_delivered("st-early"));
        chat.apply_steer_result("early steer".into(), &Ok("st-early".into()), gen);
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![("st-early".into(), false)]
        );

        // Resetting session steer state drops buffered early ids so a new
        // binding cannot inherit them.
        chat.update(&steering_delivered("st-reused"));
        chat.reset_session_steer_state();
        chat.turns.clear();
        let next_gen = chat.steer_turn_generation();
        chat.apply_steer_result(
            "new binding steer".into(),
            &Ok("st-reused".into()),
            next_gen,
        );
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![("st-reused".into(), true)]
        );
    }

    #[test]
    fn steering_delivered_unknown_id_adds_exactly_one_line_with_event_text() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&steering_delivered("st-other"));
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![("st-other".into(), false)]
        );
        let rendered = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            rendered.contains("steering: focus on tests"),
            "got: {rendered:?}"
        );
    }

    #[test]
    fn steering_delivered_replay_adds_nothing_even_after_turn_end() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&steering_delivered("st-other"));
        chat.update(&steering_delivered("st-other"));
        assert_eq!(chat.steer_pending_flags_for_test().len(), 1);
        chat.update(&turn_finished(AgentTurnStatus::Completed, None));
        chat.update(&steering_delivered("st-other"));
        assert_eq!(chat.steer_pending_flags_for_test().len(), 1);
        // Even with the row gone, the shown set keeps the replay out.
        chat.turns.clear();
        chat.update(&steering_delivered("st-other"));
        assert!(chat.steer_pending_flags_for_test().is_empty());
    }

    #[test]
    fn steering_delivered_before_own_response_leaves_one_line() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        let gen = chat.steer_turn_generation();
        chat.update(&steering_delivered("st-7"));
        let (status, submit) =
            chat.apply_steer_result("focus on tests".into(), &Ok("st-7".into()), gen);
        assert_eq!(status, "steering sent");
        assert!(submit.is_none());
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![("st-7".into(), false)]
        );
    }

    #[test]
    fn reset_session_steer_state_lets_a_steer_id_show_again() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.update(&steering_delivered("st-9"));
        chat.update(&steering_delivered("st-9"));
        assert_eq!(chat.steer_pending_flags_for_test().len(), 1);
        chat.reset_session_steer_state();
        chat.turns.clear();
        chat.update(&steering_delivered("st-9"));
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![("st-9".into(), false)]
        );
    }

    #[test]
    fn steering_delivered_gates_settlement_on_authoritative_finish_and_finish_before_ack() {
        // Accepted submission: an unrelated late TurnFinished keeps the turn
        // busy and leaves pending steers intact; the matching finish settles them.
        let mut chat = ChatComponent::default();
        chat.seed_pending_submission_for_test(1);
        let current_turn = AgentTurnId::new_v4();
        let stale_turn = AgentTurnId::new_v4();
        chat.update(&Action::TurnAccepted {
            submission_id: 1,
            turn_id: current_turn,
        });
        let gen = chat.steer_turn_generation();
        chat.apply_steer_result("stay pending".into(), &Ok("st-1".into()), gen);

        chat.update(&turn_finished_for(
            stale_turn,
            AgentTurnStatus::Completed,
            None,
        ));
        assert!(chat.busy);
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![("st-1".into(), true)]
        );

        chat.update(&turn_finished_for(
            current_turn,
            AgentTurnStatus::Completed,
            None,
        ));
        assert!(!chat.busy);
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![("st-1".into(), false)]
        );

        // Finish-before-ACK: TurnFinished arrives while awaiting TurnAccepted.
        // Steers stay pending until matching TurnAccepted confirms completion.
        let mut pre_ack = ChatComponent::default();
        pre_ack.seed_pending_submission_for_test(2);
        let fast_turn = AgentTurnId::new_v4();
        let pre_ack_gen = pre_ack.steer_turn_generation();
        pre_ack.apply_steer_result("pre-ack steer".into(), &Ok("st-2".into()), pre_ack_gen);
        pre_ack.update(&turn_finished_for(
            fast_turn,
            AgentTurnStatus::Completed,
            None,
        ));
        assert!(pre_ack.busy);
        assert_eq!(
            pre_ack.steer_pending_flags_for_test(),
            vec![("st-2".into(), true)]
        );
        pre_ack.update(&Action::TurnAccepted {
            submission_id: 2,
            turn_id: fast_turn,
        });
        assert!(!pre_ack.busy);
        assert_eq!(
            pre_ack.steer_pending_flags_for_test(),
            vec![("st-2".into(), false)]
        );
    }

    #[test]
    fn steering_delivered_late_acceptance_after_successor_turn_stays_non_pending() {
        let mut chat = ChatComponent::default();
        chat.seed_pending_submission_for_test(1);
        let first_turn = AgentTurnId::new_v4();
        chat.update(&Action::TurnAccepted {
            submission_id: 1,
            turn_id: first_turn,
        });
        chat.seed_queued_prompt_for_test("follow-up");
        let first_gen = chat.steer_turn_generation();

        // Turn 1 finishes and immediately starts the queued follow-up turn.
        let next = chat.update(&turn_finished_for(
            first_turn,
            AgentTurnStatus::Completed,
            None,
        ));
        assert!(matches!(
            next,
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "follow-up"
        ));
        assert!(chat.busy);

        // Late steer HTTP response from Turn 1 must not appear pending against Turn 2.
        chat.apply_steer_result("from turn 1".into(), &Ok("st-old".into()), first_gen);
        // A steer sent during Turn 2 gets the new generation and starts pending.
        let second_gen = chat.steer_turn_generation();
        chat.apply_steer_result("from turn 2".into(), &Ok("st-new".into()), second_gen);
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![("st-old".into(), false), ("st-new".into(), true)]
        );
    }

    #[test]
    fn steering_delivered_adopted_turn_ignores_late_unrelated_turn_finished() {
        let mut chat = ChatComponent::default();
        let observed_turn = AgentTurnId::new_v4();
        let stale_turn = AgentTurnId::new_v4();
        // Observed turn from another client: no local pending_submission_id.
        chat.update(&Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
            session_id: AgentSessionId(Uuid::nil()),
            turn_id: observed_turn,
            model: None,
        })));
        let gen = chat.steer_turn_generation();
        chat.apply_steer_result("adopted steer".into(), &Ok("st-1".into()), gen);

        chat.update(&turn_finished_for(
            stale_turn,
            AgentTurnStatus::Completed,
            None,
        ));
        assert!(chat.busy);
        assert_eq!(chat.steer_turn_generation(), gen);
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![("st-1".into(), true)]
        );

        chat.update(&turn_finished_for(
            observed_turn,
            AgentTurnStatus::Completed,
            None,
        ));
        assert!(!chat.busy);
        assert_ne!(chat.steer_turn_generation(), gen);
        assert_eq!(
            chat.steer_pending_flags_for_test(),
            vec![("st-1".into(), false)]
        );
    }

    #[test]
    fn steer_fallback_queues_behind_a_busy_turn_and_runs_now_when_idle() {
        for err in [
            SteerError::Unsupported,
            SteerError::NoActiveTurn,
            SteerError::Full,
            SteerError::Transport,
        ] {
            let mut busy = ChatComponent {
                busy: true,
                ..Default::default()
            };
            let gen = busy.steer_turn_generation();
            let (status, submit) = busy.apply_steer_result("focus".into(), &Err(err), gen);
            assert_eq!(status, "steer unavailable · queued for after the turn");
            assert!(submit.is_none());
            assert_eq!(
                busy.queued_prompts
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                vec!["focus"]
            );
            assert!(matches!(busy.turns.last(), Some(Turn::Queued(text)) if text == "focus"));
            assert!(!busy
                .turns
                .iter()
                .any(|turn| matches!(turn, Turn::Steer { .. })));
        }

        // The turn finished before the daemon answered: run the text now
        // instead of stranding it in a queue nothing will drain.
        let mut idle = ChatComponent::default();
        let gen = idle.steer_turn_generation();
        let (status, submit) =
            idle.apply_steer_result("focus".into(), &Err(SteerError::NoActiveTurn), gen);
        assert_eq!(status, "steer unavailable · sent as the next turn");
        assert!(matches!(
            submit,
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "focus"
        ));
        assert!(idle.queued_prompts.is_empty());
        assert!(matches!(idle.turns.last(), Some(Turn::User(text)) if text == "focus"));
    }

    #[test]
    fn steer_refusal_keeps_text_in_composer_ahead_of_a_new_draft() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        let gen = chat.steer_turn_generation();
        let (status, submit) =
            chat.apply_steer_result("too much".into(), &Err(SteerError::TooLong), gen);
        assert_eq!(
            status,
            "steer too long for the daemon · kept in the composer"
        );
        assert!(submit.is_none());
        assert_eq!(chat.input, "too much");

        let mut drafted = ChatComponent {
            busy: true,
            input: "new draft".into(),
            ..Default::default()
        };
        let gen = drafted.steer_turn_generation();
        let (status, _) =
            drafted.apply_steer_result("refused".into(), &Err(SteerError::Rejected), gen);
        assert_eq!(status, "daemon rejected the steer · kept in the composer");
        assert_eq!(drafted.input, "refused\nnew draft");
        assert!(drafted.queued_prompts.is_empty());
        assert!(!drafted
            .turns
            .iter()
            .any(|turn| matches!(turn, Turn::Steer { .. })));
    }

    #[test]
    fn busy_enter_footer_shows_steer_queue_interrupt_hint_only_while_busy() {
        let mut chat = ChatComponent::default();
        chat.turns.push(Turn::User("hi".into()));
        let idle = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            !idle.contains(BUSY_FOOTER_HINT),
            "idle footer must not show busy hint, got: {idle:?}"
        );

        chat.busy = true;
        let busy = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            busy.contains(BUSY_FOOTER_HINT),
            "busy footer must show exact hint, got: {busy:?}"
        );
        assert!(
            busy.contains("ctrl+enter interrupt & send · esc stop"),
            "busy footer lists the interrupt-and-send shortcut, got: {busy:?}"
        );
        chat.busy = false;
        let cleared = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            !cleared.contains("interrupt & send"),
            "footer returns to blank when busy clears, got: {cleared:?}"
        );
    }

    #[test]
    fn busy_footer_hint_hidden_while_overlay_or_dictation_owns_keys() {
        let mut chat = ChatComponent::default();
        chat.turns.push(Turn::User("hi".into()));
        chat.busy = true;

        chat.input = "/".into();
        assert!(chat.overlay_active(), "bare `/` opens the command palette");
        let palette = render_chat_to_string(&mut chat, 80, 20);
        assert!(
            !palette.contains("interrupt & send"),
            "palette owns Ctrl+Enter/Esc, got: {palette:?}"
        );

        chat.input.clear();
        chat.dictation.phase = DictationPhase::Recording;
        let dictating = render_chat_to_string(&mut chat, 80, 20);
        assert!(
            !dictating.contains("interrupt & send"),
            "dictation owns Esc, got: {dictating:?}"
        );

        chat.dictation.phase = DictationPhase::Idle;
        let normal = render_chat_to_string(&mut chat, 80, 20);
        assert!(normal.contains("interrupt & send"), "got: {normal:?}");
    }

    #[test]
    fn busy_footer_distinguishes_esc_stop_from_send_and_fits_narrow_panes() {
        let mut chat = ChatComponent::default();
        chat.turns.push(Turn::User("hi".into()));
        chat.busy = true;

        let blank = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            blank.contains("esc stop"),
            "blank composer stops: {blank:?}"
        );

        chat.input = "draft".into();
        let draft = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            draft.contains(BUSY_FOOTER_HINT_DRAFT) && !draft.contains("esc stop"),
            "draft composer: esc sends, got: {draft:?}"
        );

        for (input, full) in [
            ("", "ctrl+enter interrupt & send · esc stop"),
            ("draft", "ctrl+enter/esc interrupt & send"),
        ] {
            chat.input = input.into();
            let narrow = render_chat_to_string(&mut chat, 60, 12);
            assert!(
                narrow.contains(full),
                "60-col pane keeps whole shortcut labels, got: {narrow:?}"
            );
        }
    }

    #[test]
    fn enter_while_busy_queues_fifo_and_finish_submits_next() {
        let mut chat = ChatComponent {
            input: "first follow-up".into(),
            busy: true,
            ..Default::default()
        };
        let first = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert!(matches!(first, Some(Action::Status(message)) if message.contains("1 waiting")));
        chat.input = "second follow-up".into();
        let second = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert!(matches!(second, Some(Action::Status(message)) if message.contains("2 waiting")));
        assert!(chat.input.is_empty());
        assert_eq!(chat.queued_prompts.len(), 2);

        let next = chat.update(&turn_finished(AgentTurnStatus::Completed, None));
        assert!(matches!(
            next,
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "first follow-up"
        ));
        assert!(chat.is_busy());
        assert_eq!(
            chat.queued_prompts.front().map(String::as_str),
            Some("second follow-up")
        );
        assert!(matches!(chat.turns.first(), Some(Turn::User(text)) if text == "first follow-up"));
        assert!(
            matches!(chat.turns.get(1), Some(Turn::Queued(text)) if text == "second follow-up")
        );
    }

    #[test]
    fn cancellation_pauses_follow_ups_until_explicit_empty_enter() {
        let mut chat = ChatComponent {
            input: "do this after".into(),
            busy: true,
            ..Default::default()
        };
        let queued = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert!(matches!(queued, Some(Action::Status(_))));

        let interrupt = chat.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(interrupt, Some(Action::InterruptTurn)));
        chat.update(&Action::InterruptTurn);
        let terminal = chat.update(&turn_finished(AgentTurnStatus::Cancelled, None));

        assert!(matches!(terminal, Some(Action::Status(message)) if message.contains("paused")));
        assert!(!chat.is_busy());
        assert!(chat.queued_prompts_paused);
        assert_eq!(
            chat.queued_prompts.front().map(String::as_str),
            Some("do this after")
        );

        let resumed = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            resumed,
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "do this after"
        ));
    }

    #[test]
    fn failed_turn_pauses_follow_ups_instead_of_retry_storming() {
        let mut chat = ChatComponent {
            input: "queued behind failure".into(),
            busy: true,
            ..Default::default()
        };
        let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));

        let terminal = chat.update(&turn_finished(
            AgentTurnStatus::Failed,
            Some("provider authentication failed"),
        ));

        assert!(
            matches!(terminal, Some(Action::Status(message)) if message.contains("failed") && message.contains("paused"))
        );
        assert!(chat.queued_prompts_paused);
        assert_eq!(chat.queued_prompts.len(), 1);
        assert!(!chat.is_busy());
    }

    #[test]
    fn model_switch_holds_fifo_until_the_save_path_releases_it() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        let model_pause = chat.pause_queued_prompts_for_model();
        chat.input = "run on the new model".into();
        let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));

        assert!(chat
            .update(&turn_finished(AgentTurnStatus::Completed, None))
            .is_none());
        assert!(chat.queued_prompts_paused);
        assert!(chat
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_none());
        assert!(chat.release_recovered_queued_prompt().is_none());
        assert_eq!(chat.paused_queued_prompt_count(), 1);
        let released = chat.release_model_queued_prompt(model_pause);
        assert!(matches!(
            released,
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "run on the new model"
        ));
    }

    #[test]
    fn later_terminal_pause_beats_earlier_model_save_release() {
        for status in [AgentTurnStatus::Failed, AgentTurnStatus::Cancelled] {
            let mut chat = ChatComponent {
                busy: true,
                ..Default::default()
            };
            let model_pause = chat.pause_queued_prompts_for_model();
            chat.input = "must remain paused".into();
            let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
            let error = matches!(status, AgentTurnStatus::Failed).then_some("provider failed");

            let _ = chat.update(&turn_finished(status, error));
            assert!(chat.release_model_queued_prompt(model_pause).is_none());
            assert!(chat.release_recovered_queued_prompt().is_none());
            assert_eq!(chat.paused_queued_prompt_count(), 1);
            assert!(!chat.is_busy());
            chat.input = "also stays paused".into();
            assert!(matches!(
                chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Some(Action::Status(message)) if message.contains("queued")
            ));
            assert_eq!(chat.paused_queued_prompt_count(), 2);
            assert!(!chat.is_busy());

            // A model selection made AFTER the terminal outcome is an explicit
            // recovery action and may release the newer barrier.
            let recovery_pause = chat.pause_queued_prompts_for_model();
            assert!(matches!(
                chat.release_model_queued_prompt(recovery_pause),
                Some(Action::SubmitPrompt { prompt, .. }) if prompt == "must remain paused"
            ));
        }
    }

    #[test]
    fn stop_clears_fifo_but_preserves_pending_model_layer() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        let model_generation = chat.pause_queued_prompts_for_model();
        chat.input = "old queued".into();
        let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));

        let stop = chat.run_slash("/stop", "").expect("interrupt action");
        chat.update(&stop);
        assert!(chat.queued_prompts.is_empty());
        let _ = chat.update(&turn_finished(AgentTurnStatus::Cancelled, None));
        chat.input = "future work".into();
        let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(chat.paused_queued_prompt_count(), 1);
        assert!(chat
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_none());
        assert_eq!(chat.paused_queued_prompt_count(), 1);
        assert!(matches!(
            chat.release_model_queued_prompt(model_generation),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "future work"
        ));
    }

    #[test]
    fn idle_sync_resolves_interrupt_owner_after_outcome_unknown_stop() {
        let mut stopped = ChatComponent {
            input: "root".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            stopped.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected root submission");
        };
        stopped.update(&Action::TurnOutcomeUnknown {
            submission_id,
            session_id: AgentSessionId(Uuid::from_u128(9940)),
            err: "ack lost".into(),
        });
        let stop = stopped.run_slash("/stop", "").expect("stop action");
        stopped.update(&stop);
        stopped.load_synchronized_history(Vec::new());
        stopped.resolve_interrupt_after_idle_sync();
        stopped.input = "future".into();
        assert!(matches!(
            stopped.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "future"
        ));

        let mut escaped = ChatComponent {
            input: "root".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            escaped.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected root submission");
        };
        escaped.input = "follow-up".into();
        let _ = escaped.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        escaped.update(&Action::TurnOutcomeUnknown {
            submission_id,
            session_id: AgentSessionId(Uuid::from_u128(9941)),
            err: "ack lost".into(),
        });
        escaped.update(&Action::InterruptTurn);
        escaped.load_synchronized_history(Vec::new());
        escaped.resolve_interrupt_after_idle_sync();
        assert!(escaped.release_recovered_queued_prompt().is_none());
        assert!(matches!(
            escaped.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "follow-up"
        ));
    }

    #[test]
    fn interrupt_before_outcome_unknown_keeps_follow_up_paused_after_idle_sync() {
        let mut chat = ChatComponent {
            input: "root".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected root submission");
        };
        chat.input = "follow-up".into();
        let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        let interrupt = chat
            .handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .expect("interrupt action");
        chat.update(&interrupt);
        chat.update(&Action::TurnOutcomeUnknown {
            submission_id,
            session_id: AgentSessionId(Uuid::from_u128(9942)),
            err: "ack lost".into(),
        });

        chat.load_synchronized_history(Vec::new());
        chat.resolve_interrupt_after_idle_sync();
        assert!(
            chat.release_recovered_queued_prompt().is_none(),
            "a lost acknowledgement must not undo the operator's stop intent"
        );
        assert_eq!(chat.paused_queued_prompt_count(), 1);
        assert!(matches!(
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "follow-up"
        ));
    }

    #[test]
    fn completed_turn_converts_interrupt_to_releasable_terminal_pause() {
        let mut chat = ChatComponent {
            busy: true,
            ..Default::default()
        };
        chat.input = "wait".into();
        let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        chat.update(&Action::InterruptTurn);

        let outcome = chat.update(&turn_finished(AgentTurnStatus::Completed, None));

        assert!(
            matches!(outcome, Some(Action::Status(message)) if message.contains("completed before interrupt"))
        );
        assert!(!chat.is_busy());
        assert!(matches!(
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "wait"
        ));
    }

    #[test]
    fn stop_and_markdown_prefixed_stop_clear_the_fifo_before_interrupting() {
        for command in ["/stop", "`/stop"] {
            let mut chat = ChatComponent {
                busy: true,
                ..Default::default()
            };
            for prompt in ["first", "second"] {
                chat.input = prompt.into();
                let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
            }
            chat.input = command.into();

            let action = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

            assert!(matches!(action, Some(Action::InterruptTurn)));
            assert!(chat.queued_prompts.is_empty());
            assert!(!chat
                .turns
                .iter()
                .any(|turn| matches!(turn, Turn::Queued(_))));
        }
    }

    #[test]
    fn queued_finish_before_ack_releases_fifo_after_acceptance() {
        let mut chat = ChatComponent {
            input: "root".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected root submission");
        };
        chat.input = "follow-up".into();
        let queued = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert!(matches!(queued, Some(Action::Status(_))));

        let turn_id = AgentTurnId(Uuid::from_u128(9901));
        assert!(chat
            .update(&turn_finished_for(
                turn_id,
                AgentTurnStatus::Completed,
                None
            ))
            .is_none());
        assert!(chat.is_busy(), "ack is still unresolved");

        let next = chat.update(&Action::TurnAccepted {
            submission_id,
            turn_id,
        });
        assert!(matches!(
            next,
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "follow-up"
        ));
        assert!(chat.is_busy());
    }

    #[test]
    fn failed_or_cancelled_finish_before_ack_preserves_truthful_paused_status() {
        for (index, status, expected) in [
            (0_u128, AgentTurnStatus::Failed, "turn failed"),
            (1_u128, AgentTurnStatus::Cancelled, "turn interrupted"),
        ] {
            let mut chat = ChatComponent {
                input: "root".into(),
                ..Default::default()
            };
            let Some(Action::SubmitPrompt { submission_id, .. }) =
                chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            else {
                panic!("expected root submission");
            };
            chat.input = "follow-up".into();
            let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
            let turn_id = AgentTurnId(Uuid::from_u128(9910 + index));
            let error = matches!(status, AgentTurnStatus::Failed).then_some("provider failed");

            assert!(chat
                .update(&turn_finished_for(turn_id, status, error))
                .is_none());
            assert!(chat.is_busy(), "ACK is still unresolved");
            chat.update(&Action::InterruptTurn);

            let outcome = chat.update(&Action::TurnAccepted {
                submission_id,
                turn_id,
            });
            assert!(
                matches!(outcome, Some(Action::Status(message)) if message.contains(expected) && message.contains("paused")),
                "{status:?} must retain its real terminal outcome"
            );
            assert!(!chat.is_busy());
            assert_eq!(chat.queued_prompts.len(), 1);
            assert!(chat.queued_prompts_paused);
            assert!(matches!(
                chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Some(Action::SubmitPrompt { prompt, .. }) if prompt == "follow-up"
            ));
        }
    }

    #[test]
    fn pre_ack_terminal_outcome_beats_later_unknown_probe_recovery() {
        for (index, status) in [
            (0_u128, AgentTurnStatus::Failed),
            (1_u128, AgentTurnStatus::Cancelled),
        ] {
            let mut chat = ChatComponent {
                input: "root".into(),
                ..Default::default()
            };
            let Some(Action::SubmitPrompt { submission_id, .. }) =
                chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            else {
                panic!("expected root submission");
            };
            chat.input = "follow-up".into();
            let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
            let error = matches!(status, AgentTurnStatus::Failed).then_some("provider failed");
            let _ = chat.update(&turn_finished_for(
                AgentTurnId(Uuid::from_u128(9920 + index)),
                status,
                error,
            ));

            chat.update(&Action::TurnOutcomeUnknown {
                submission_id,
                session_id: AgentSessionId(Uuid::from_u128(9930 + index)),
                err: "ack connection closed".into(),
            });
            assert!(chat.is_busy(), "probe still owns activity resolution");
            chat.load_synchronized_history(Vec::new());

            assert!(chat.release_recovered_queued_prompt().is_none());
            assert_eq!(chat.paused_queued_prompt_count(), 1);
            assert!(matches!(
                chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Some(Action::SubmitPrompt { prompt, .. }) if prompt == "follow-up"
            ));
        }
    }

    #[test]
    fn definite_failures_and_busy_rejections_preserve_follow_up_fifo() {
        let mut failed = ChatComponent {
            input: "root".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            failed.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected root submission");
        };
        failed.input = "follow-up".into();
        let _ = failed.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        failed.update(&Action::TurnSendFailed {
            submission_id,
            prompt: "root".into(),
            err: "connect failed".into(),
        });
        assert_eq!(
            failed.queued_prompts.front().map(String::as_str),
            Some("follow-up")
        );
        assert!(failed
            .turns
            .iter()
            .any(|turn| matches!(turn, Turn::Queued(text) if text == "follow-up")));
        assert!(matches!(
            failed.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "root"
        ));
        assert_eq!(
            failed.queued_prompts.front().map(String::as_str),
            Some("follow-up"),
            "retrying the definitely-unsent root preserves later FIFO"
        );

        let mut busy = ChatComponent {
            input: "root".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            busy.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected root submission");
        };
        busy.input = "follow-up".into();
        let _ = busy.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        busy.update(&Action::TurnSessionBusy {
            submission_id,
            session_id: AgentSessionId(Uuid::from_u128(9902)),
            binding_generation: 1,
            prompt: "root".into(),
        });
        assert_eq!(
            busy.queued_prompts
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["root", "follow-up"]
        );
        let next = busy.update(&turn_finished(AgentTurnStatus::Completed, None));
        assert!(matches!(
            next,
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "root"
        ));
    }

    #[test]
    fn definite_failure_preserves_new_draft_behind_restored_root() {
        let mut chat = ChatComponent {
            input: "root".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected root submission");
        };
        chat.input = "new draft".into();

        chat.update(&Action::TurnSendFailed {
            submission_id,
            prompt: "root".into(),
            err: "connect failed".into(),
        });

        assert_eq!(chat.input, "root");
        assert_eq!(
            chat.queued_prompts
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["new draft"]
        );
        assert!(matches!(
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "root"
        ));
    }

    #[test]
    fn definite_failure_preserves_equal_text_as_a_distinct_draft() {
        let mut chat = ChatComponent {
            input: "same".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected root submission");
        };
        chat.input = "same".into();

        chat.update(&Action::TurnSendFailed {
            submission_id,
            prompt: "same".into(),
            err: "connect failed".into(),
        });

        assert_eq!(chat.input, "same");
        assert_eq!(chat.queued_prompts.len(), 1);
        assert_eq!(
            chat.queued_prompts.front().map(String::as_str),
            Some("same")
        );
    }

    #[test]
    fn definite_failure_preserves_model_barrier_and_retries_root_before_follow_up() {
        let mut chat = ChatComponent {
            input: "root".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected root submission");
        };
        let model_generation = chat.pause_queued_prompts_for_model();
        chat.input = "follow-up".into();
        let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        chat.update(&Action::InterruptTurn);

        chat.update(&Action::TurnSendFailed {
            submission_id,
            prompt: "root".into(),
            err: "connect failed".into(),
        });

        assert_eq!(
            chat.queued_prompts
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["root", "follow-up"]
        );
        assert!(chat.input.is_empty());
        assert!(chat.queued_prompts_paused);
        assert!(matches!(
            chat.release_model_queued_prompt(model_generation),
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "root"
        ));
        assert_eq!(
            chat.queued_prompts.front().map(String::as_str),
            Some("follow-up")
        );
    }

    #[test]
    fn fenced_same_session_history_preserves_busy_rejection_fifo() {
        let mut chat = ChatComponent {
            input: "root".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected root submission");
        };
        chat.input = "follow-up".into();
        let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        chat.update(&Action::TurnSessionBusy {
            submission_id,
            session_id: AgentSessionId(Uuid::from_u128(9903)),
            binding_generation: 1,
            prompt: "root".into(),
        });

        chat.load_synchronized_history(Vec::new());
        assert_eq!(
            chat.queued_prompts
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["root", "follow-up"]
        );
        let next = chat.release_recovered_queued_prompt();
        assert!(matches!(
            next,
            Some(Action::SubmitPrompt { prompt, .. }) if prompt == "root"
        ));
    }

    #[test]
    fn history_replacement_drops_session_local_queue_and_anchor() {
        let mut chat = ChatComponent {
            input: "follow-up".into(),
            busy: true,
            ..Default::default()
        };
        let _ = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        let _ = render_chat_to_string(&mut chat, 50, 12);
        assert!(!chat.queued_prompts.is_empty());
        assert!(chat.last_wrapped_rows.is_some());

        chat.load_history(Vec::new());
        assert!(chat.queued_prompts.is_empty());
        assert!(chat.last_wrapped_rows.is_none());
        assert!(chat.last_viewport_rows.is_none());
        assert!(!chat
            .turns
            .iter()
            .any(|turn| matches!(turn, Turn::Queued(_))));
    }

    #[test]
    fn detached_scrollback_stays_on_same_wrapped_row_during_growth() {
        let mut chat = ChatComponent::default();
        for index in 0..40 {
            chat.turns
                .push(Turn::User(format!("historical row {index}")));
        }
        let _ = render_chat_to_string(&mut chat, 50, 12);
        chat.scroll_back = 12;
        let _ = render_chat_to_string(&mut chat, 50, 12);
        let top_before = chat.transcript_top;

        chat.turns.push(Turn::Assistant(
            "new streamed output that wraps across several terminal rows without stealing focus"
                .into(),
        ));
        let _ = render_chat_to_string(&mut chat, 50, 12);

        assert_eq!(chat.transcript_top, top_before);
        assert!(
            chat.scroll_back > 12,
            "growth is absorbed below the viewport"
        );

        chat.input = "composer\ngrows\nwithout\nmoving\nscrollback".into();
        let top_before_resize = chat.transcript_top;
        let _ = render_chat_to_string(&mut chat, 50, 12);
        assert_eq!(
            chat.transcript_top, top_before_resize,
            "viewport-height changes are absorbed below the anchored top row"
        );
    }

    #[test]
    fn streaming_markdown_reuses_history_through_scrollback_and_resize() {
        let mut chat = ChatComponent::default();
        chat.load_history(
            (0..16)
                .map(|i| crate::shell::sessions::HistoryMsg {
                    role: "assistant".into(),
                    text: format!("Historical reply {i}\n\n```rust\nlet previous = {i};\n```"),
                })
                .collect::<Vec<_>>(),
        );
        chat.busy = true;
        chat.turns.push(Turn::User("next".into()));
        chat.update(&text_delta("Settled paragraph\n\nLive"));
        render_chat_to_string(&mut chat, 50, 12);
        let warm = chat.md.stats();

        chat.scroll_back = 12;
        let frame = render_chat_to_string(&mut chat, 50, 12);
        let anchored = frame.lines().nth(usize::from(chat.transcript_rect.y));
        let top = chat.transcript_top;
        assert_eq!(
            chat.md.stats(),
            warm,
            "scrollback only changes the viewport"
        );

        for _ in 0..8 {
            chat.update(&text_delta(" 雪"));
            let frame = render_chat_to_string(&mut chat, 50, 12);
            assert_eq!(chat.transcript_top, top);
            assert_eq!(
                frame.lines().nth(usize::from(chat.transcript_rect.y)),
                anchored
            );
        }
        let streamed = chat.md.stats();
        assert_eq!(streamed.scanned_bytes - warm.scanned_bytes, 176);
        assert_eq!(streamed.rendered_blocks - warm.rendered_blocks, 8);

        chat.scroll_back = 0;
        let last_live = render_chat_to_string(&mut chat, 32, 14);
        assert!(last_live.contains("Live 雪"));
        chat.update(&turn_finished(AgentTurnStatus::Completed, None));
        let finished = render_chat_to_string(&mut chat, 32, 14);
        for y in chat.transcript_rect.y..chat.transcript_rect.bottom() {
            assert_eq!(
                last_live.lines().nth(usize::from(y)),
                finished.lines().nth(usize::from(y))
            );
        }
        render_chat_to_string(&mut chat, 68, 10);
        assert_eq!(
            chat.md.stats(),
            streamed,
            "finalization and resize reuse even EOF blocks"
        );
    }

    #[test]
    fn stale_submission_failure_cannot_rollback_same_prompt_after_rebind() {
        let mut chat = ChatComponent {
            input: "same prompt".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt {
            submission_id: stale_id,
            ..
        }) = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected first submission");
        };
        chat.load_history(Vec::new());
        chat.input = "same prompt".into();
        let Some(Action::SubmitPrompt {
            submission_id: current_id,
            ..
        }) = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected rebound submission");
        };
        assert_ne!(stale_id, current_id);

        chat.update(&Action::TurnSendFailed {
            submission_id: stale_id,
            prompt: "same prompt".into(),
            err: "offline".into(),
        });

        assert!(chat.has_pending_submission(current_id));
        assert!(chat.is_busy());
        assert_eq!(
            chat.turns
                .iter()
                .filter(|turn| matches!(turn, Turn::User(text) if text == "same prompt"))
                .count(),
            1
        );
        assert!(chat.input.is_empty());
    }

    #[test]
    fn outcome_unknown_keeps_optimistic_echo_and_does_not_restore_prompt() {
        let mut chat = ChatComponent {
            input: "side effecting prompt".into(),
            ..Default::default()
        };
        let Some(Action::SubmitPrompt { submission_id, .. }) =
            chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected tagged submission");
        };

        chat.update(&Action::TurnOutcomeUnknown {
            submission_id,
            session_id: AgentSessionId(Uuid::from_u128(71)),
            err: "response body ended unexpectedly".into(),
        });

        assert!(chat.input.is_empty(), "unknown outcomes must not restore");
        assert!(chat
            .turns
            .iter()
            .any(|turn| matches!(turn, Turn::User(text) if text == "side effecting prompt")));
        assert!(!chat.has_pending_turn_submission());
        assert!(
            chat.is_busy(),
            "unknown acknowledgement must keep input locked until synchronized"
        );
    }

    #[test]
    fn hidden_thinking_keeps_tools_in_one_collapsed_group() {
        // Tool -> suppressed Thinking -> Tool remains one execution burst. The
        // user boundary above it keeps its normal blank separator.
        let mut chat = ChatComponent::default();
        chat.turns.push(Turn::User("go".into()));
        add_tool(&mut chat, "alpha", "out a");
        chat.turns.push(Turn::Thinking("hidden reasoning".into()));
        add_tool(&mut chat, "beta", "out b");
        let screen = render_chat_to_string(&mut chat, 80, 20);
        let rows: Vec<&str> = screen.lines().collect();
        let user_row = rows.iter().position(|line| line.contains("go")).unwrap();
        let group_row = rows
            .iter()
            .position(|line| line.contains("tools · 2 · 2 done"))
            .unwrap_or_else(|| panic!("group not painted: {screen:?}"));

        assert!(group_row > user_row + 1, "user boundary keeps a gap");
        assert!(!screen.contains("alpha"));
        assert!(!screen.contains("beta"));
        assert!(!screen.contains("thinking"));
    }

    #[test]
    fn open_drawer_marker_paints_above_the_tail_and_oldest_rows_are_hidden() {
        // 45 output lines in an open drawer: exactly the newest 40 paint, the
        // "5 earlier lines" omission marker sits ABOVE the tail (the omitted
        // rows are chronologically older than every visible one), and the
        // oldest line's text is gone from the screen entirely.
        let mut chat = ChatComponent::default();
        let out: String = (1..=45).map(|i| format!("row-{i:03}\n")).collect();
        let id = add_tool(&mut chat, "bash", &out);
        chat.toggle_drawer(&id);
        let screen = render_chat_to_string(&mut chat, 80, 55);

        let body_rows = screen.lines().filter(|l| l.contains("row-0")).count();
        assert_eq!(body_rows, 40, "exactly DRAWER_BODY_ROWS tail rows paint");
        assert!(
            !screen.contains("row-001"),
            "oldest hidden line never paints"
        );
        let marker_idx = screen
            .lines()
            .position(|l| l.contains("5 earlier lines"))
            .expect("omission marker painted");
        let first_tail_idx = screen
            .lines()
            .position(|l| l.contains("row-006"))
            .expect("oldest visible tail row painted");
        assert!(
            marker_idx < first_tail_idx,
            "marker (row {marker_idx}) must paint ABOVE the tail (first tail row {first_tail_idx})"
        );
    }

    #[test]
    fn open_running_tool_with_empty_output_shows_placeholder() {
        let mut chat = ChatComponent::default();
        chat.turns.push(Turn::Tool {
            id: ocean_agent_sdk::ToolCallId::new_v4(),
            name: "bash".to_string(),
            args_json: serde_json::Value::Null,
            output: String::new(),
            status: ToolStatus::Running,
            diff: None,
            expanded: true,
            live: None,
        });
        let screen = render_chat_to_string(&mut chat, 80, 12);
        assert!(
            screen.contains("(no output yet)"),
            "open Running drawer with no output shows the placeholder: {screen:?}"
        );
    }

    #[test]
    fn a_running_call_shows_its_clock_and_newest_output_until_the_result_comes() {
        let (session_id, turn_id) = (AgentSessionId::new_v4(), AgentTurnId::new_v4());
        let send = |chat: &mut ChatComponent, event| {
            chat.update(&Action::AgentEvent(Box::new(event)));
        };
        let start = |chat: &mut ChatComponent, started_at_ms| {
            let id = ocean_agent_sdk::ToolCallId::new_v4();
            let event = AgentTurnEvent::ToolCallStarted {
                session_id,
                turn_id,
                call: ocean_agent_sdk::ToolCall {
                    id: id.clone(),
                    name: "bash".into(),
                    args_json: serde_json::Value::Null,
                },
                started_at_ms,
            };
            send(chat, event);
            id
        };
        let piece = |id: &ToolCallId, offset, chunk: &str| AgentTurnEvent::ToolCallChunk {
            session_id,
            turn_id,
            call_id: id.clone(),
            offset: Some(offset),
            chunk: chunk.into(),
        };
        let finish = |id: &ToolCallId, output: &str| AgentTurnEvent::ToolCallFinished {
            session_id,
            turn_id,
            call_id: id.clone(),
            result: ocean_agent_sdk::ToolResult {
                ok: true,
                output: output.into(),
                metadata_json: None,
            },
        };

        let mut chat = ChatComponent {
            busy: true,
            ..ChatComponent::default()
        };
        // Half a second of room, so that a slow test sees the same second.
        let started_at_ms = unix_ms() - 42_500;
        let id = start(&mut chat, Some(started_at_ms));
        send(
            &mut chat,
            piece(&id, 0, "first\nCompiling 1\rCompiling 2\r"),
        );
        let screen = render_chat_to_string(&mut chat, 80, 12);
        assert!(screen.contains("bash · running 42s"), "{screen}");
        assert!(screen.contains("      Compiling 2 "), "{screen}");
        assert!(!screen.contains("first"), "{screen}");
        assert!(!chat.clock_moved(started_at_ms + 42_900));
        assert!(chat.clock_moved(started_at_ms + 43_000));

        chat.toggle_drawer(&id);
        send(&mut chat, piece(&id, 30, "\nlast\n"));
        let screen = render_chat_to_string(&mut chat, 80, 12);
        for line in ["│ first", "│ Compiling 2", "│ last"] {
            assert!(screen.contains(line), "{line}: {screen}");
        }
        // A new connection names the call again.
        let again = AgentTurnEvent::ToolCallStarted {
            session_id,
            turn_id,
            call: ocean_agent_sdk::ToolCall {
                id: id.clone(),
                name: "bash".into(),
                args_json: serde_json::Value::Null,
            },
            started_at_ms: Some(started_at_ms),
        };
        send(&mut chat, again);
        assert_eq!(chat.turns.len(), 1);
        assert!(render_chat_to_string(&mut chat, 80, 12).contains("│ last"));
        send(&mut chat, piece(&id, 500, "after a gap\n"));
        let screen = render_chat_to_string(&mut chat, 80, 12);
        assert!(screen.contains("after a gap") && !screen.contains("first"));

        chat.busy = false;
        let screen = render_chat_to_string(&mut chat, 80, 12);
        assert!(screen.contains("after a gap") && !screen.contains("42s"));
        chat.busy = true;

        // A second call makes a group, which is closed.
        let other = start(&mut chat, Some(started_at_ms));
        send(&mut chat, piece(&other, 0, "of the group\n"));
        let screen = render_chat_to_string(&mut chat, 80, 12);
        assert!(screen.contains("tools · 2 · 2 running 42s"), "{screen}");
        assert!(screen.contains("    of the group"), "{screen}");

        send(&mut chat, finish(&id, "first\nlast\n\n[exit 0]"));
        send(&mut chat, finish(&other, ""));
        send(&mut chat, piece(&id, 506, "late\n"));
        for (id, text) in [(&id, "first\nlast\n\n[exit 0]"), (&other, "")] {
            let Some(Turn::Tool { output, live, .. }) = chat.tool_by_id(id) else {
                panic!("no call");
            };
            assert_eq!((output.as_str(), live.is_none()), (text, true));
        }
        let screen = render_chat_to_string(&mut chat, 80, 12);
        assert!(!screen.contains("42s") && !screen.contains("late"));
        assert!(!chat.clock_moved(started_at_ms + 60_000));
    }

    #[test]
    fn streaming_events_never_flip_a_calls_local_expanded() {
        use ocean_agent_sdk::{ToolCall, ToolResult};
        let sid = AgentSessionId::new_v4();
        let tid = AgentTurnId::new_v4();
        let cid = ocean_agent_sdk::ToolCallId::new_v4();
        let started = |id: &ToolCallId| {
            Action::AgentEvent(Box::new(AgentTurnEvent::ToolCallStarted {
                session_id: sid,
                turn_id: tid,
                call: ToolCall {
                    id: id.clone(),
                    name: "bash".to_string(),
                    args_json: serde_json::Value::Null,
                },
                started_at_ms: None,
            }))
        };
        let chunk = |id: &ToolCallId| {
            Action::AgentEvent(Box::new(AgentTurnEvent::ToolCallChunk {
                session_id: sid,
                turn_id: tid,
                call_id: id.clone(),
                offset: None,
                chunk: "streamed\n".to_string(),
            }))
        };
        let finished = |id: &ToolCallId| {
            Action::AgentEvent(Box::new(AgentTurnEvent::ToolCallFinished {
                session_id: sid,
                turn_id: tid,
                call_id: id.clone(),
                result: ToolResult {
                    ok: true,
                    output: "done".to_string(),
                    metadata_json: None,
                },
            }))
        };

        let mut chat = ChatComponent::default();
        chat.update(&started(&cid));
        assert!(!expanded_of(&chat, &cid), "a Running tool starts closed");

        // Opened locally: chunks and completion must not flip it back.
        chat.toggle_drawer(&cid);
        chat.update(&chunk(&cid));
        assert!(
            expanded_of(&chat, &cid),
            "ToolCallChunk must not flip expanded"
        );
        chat.update(&finished(&cid));
        assert!(
            expanded_of(&chat, &cid),
            "ToolCallFinished must not flip expanded"
        );

        // Left closed: streaming must not open it either.
        let cid2 = ocean_agent_sdk::ToolCallId::new_v4();
        chat.update(&started(&cid2));
        chat.update(&chunk(&cid2));
        chat.update(&finished(&cid2));
        assert!(
            !expanded_of(&chat, &cid2),
            "streaming must never open a closed drawer"
        );
    }

    #[test]
    fn ctrl_o_override_opens_bodies_while_local_state_stays_independent() {
        let mut chat = ChatComponent::default();
        let alpha = add_tool(&mut chat, "alpha", "alpha-body-text");
        let beta = add_tool(&mut chat, "beta", "beta-body-text");

        // Global ⌃O: both bodies paint even though every local flag is closed.
        chat.handle_key(ctrl('o'));
        let screen = render_chat_to_string(&mut chat, 80, 24);
        assert!(screen.contains("alpha-body-text"), "⌃O opens alpha's body");
        assert!(screen.contains("beta-body-text"), "⌃O opens beta's body");
        assert!(
            !expanded_of(&chat, &alpha) && !expanded_of(&chat, &beta),
            "the global override never rewrites per-call local flags"
        );

        // Override off: local state is still independent afterward.
        chat.handle_key(ctrl('o'));
        chat.toggle_drawer(&alpha);
        let screen = render_chat_to_string(&mut chat, 80, 24);
        assert!(screen.contains("alpha-body-text"), "local open survives ⌃O");
        assert!(
            !screen.contains("beta-body-text"),
            "beta stays closed — locals are independent"
        );
    }

    #[test]
    fn click_during_active_overlay_does_not_toggle_drawer() {
        let mut chat = ChatComponent::default();
        let id = add_tool(&mut chat, "alpha", "x");
        let screen = render_chat_to_string(&mut chat, 80, 16);
        let row = screen
            .lines()
            .position(|l| l.contains("alpha"))
            .expect("header painted") as u16;

        // ⌃R search overlay up: its rows paint OVER the transcript, so a click
        // on the header row must not fall through to the drawer underneath.
        chat.search = Some(HistorySearch::default());
        click_row(&mut chat, row);
        assert!(
            !expanded_of(&chat, &id),
            "search-overlay click fell through"
        );

        // `/` palette up: same guard.
        chat.search = None;
        chat.input = "/mod".into();
        click_row(&mut chat, row);
        assert!(
            !expanded_of(&chat, &id),
            "palette-overlay click fell through"
        );

        // Overlays dismissed: the very same click toggles again.
        chat.input.clear();
        click_row(&mut chat, row);
        assert!(expanded_of(&chat, &id), "plain click still toggles");
    }

    #[test]
    fn down_drag_up_sweep_does_not_toggle_drawer() {
        // A drag-to-select-text gesture arms on the same Down as a click; the
        // Drag in between must disarm the pending toggle so sweeping a text
        // selection across a header never flips it.
        let mut chat = ChatComponent::default();
        let id = add_tool(&mut chat, "alpha", "x");
        let screen = render_chat_to_string(&mut chat, 80, 16);
        let row = screen
            .lines()
            .position(|l| l.contains("alpha"))
            .expect("header painted") as u16;

        chat.handle_mouse(mouse_at(MouseEventKind::Down(MouseButton::Left), row));
        chat.handle_mouse(mouse_at(MouseEventKind::Drag(MouseButton::Left), row));
        chat.handle_mouse(mouse_at(MouseEventKind::Up(MouseButton::Left), row));
        assert!(
            !expanded_of(&chat, &id),
            "a selection sweep is not a click — no toggle"
        );
        assert!(chat.focused_drawer.is_none(), "sweep must not steal focus");
    }

    #[test]
    fn palette_render_contains_no_diamond_glyph() {
        let mut chat = chat_with("/");
        let screen = render_chat_to_string(&mut chat, 80, 24);
        assert!(
            screen.contains("commands"),
            "palette popup painted: {screen:?}"
        );
        assert!(
            !screen.contains('◆'),
            "no decorative diamond anywhere on the palette screen"
        );
    }

    #[test]
    fn link_mask_color_maps_index_to_one_based_rgb_bytes() {
        assert_eq!(link_mask_color(0), Color::Rgb(1, 0, 0));
        assert_eq!(link_mask_color(1), Color::Rgb(2, 0, 0));
        assert_eq!(link_mask_color(254), Color::Rgb(255, 0, 0));
        // The low byte wraps into the green channel.
        assert_eq!(link_mask_color(255), Color::Rgb(0, 1, 0));
        assert_eq!(link_mask_color(256), Color::Rgb(1, 1, 0));
        // And green wraps into blue.
        assert_eq!(link_mask_color(0xffff), Color::Rgb(0, 0, 1));
        assert_eq!(link_mask_color(0x1_0000), Color::Rgb(1, 0, 1));
    }

    #[test]
    fn link_mask_color_is_deterministic_and_unique_per_index() {
        let colors: Vec<Color> = (0..1024).map(link_mask_color).collect();
        assert_eq!(colors, (0..1024).map(link_mask_color).collect::<Vec<_>>());
        let unique: std::collections::HashSet<String> =
            colors.iter().map(|color| format!("{color:?}")).collect();
        assert_eq!(unique.len(), colors.len());
        // Index zero is never the background black used for unmarked cells.
        assert_ne!(link_mask_color(0), Color::Rgb(0, 0, 0));
    }

    // ── interrupt-and-send ────────────────────────────────────────────────────

    fn busy_chat_with(input: &str) -> ChatComponent {
        ChatComponent {
            busy: true,
            input: input.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn busy_ctrl_enter_and_esc_with_text_interrupt_and_send() {
        let ctrl_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
        for event in [ctrl_enter, key(KeyCode::Esc)] {
            let mut chat = busy_chat_with("  do the other thing  ");
            chat.cursor = Some(3);
            chat.scroll_back = 7;
            let action = chat.handle_key(event);
            assert!(
                matches!(&action, Some(Action::InterruptAndSend { prompt }) if prompt == "do the other thing"),
                "got {action:?}"
            );
            assert!(chat.input.is_empty());
            assert_eq!(chat.cursor, None);
            assert_eq!(chat.scroll_back, 0);
            assert_eq!(chat.menu_sel, 0);
            assert_eq!(chat.mention_sel, 0);
            assert_eq!(
                chat.history.entries().last().map(String::as_str),
                Some("do the other thing")
            );
        }
    }

    #[test]
    fn busy_esc_with_blank_composer_still_interrupts_and_ctrl_enter_is_inert() {
        for input in ["", "   "] {
            let mut chat = busy_chat_with(input);
            assert!(matches!(
                chat.handle_key(key(KeyCode::Esc)),
                Some(Action::InterruptTurn)
            ));
            assert!(chat
                .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL))
                .is_none());
            assert_eq!(chat.input, input);
        }
    }

    #[test]
    fn idle_ctrl_enter_submits_like_enter() {
        let mut chat = chat_with("hello");
        let action = chat.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
        assert!(matches!(
            action,
            Some(Action::SubmitPrompt { ref prompt, .. }) if prompt == "hello"
        ));
        assert!(chat.busy);
    }

    #[test]
    fn busy_esc_keeps_palette_mention_and_search_first_claim() {
        // Slash palette.
        let mut chat = busy_chat_with("/mo");
        assert!(chat.handle_key(key(KeyCode::Esc)).is_none());
        assert!(chat.input.is_empty());

        // Mention picker: Esc drops the sigil and keeps the text.
        let mut chat = busy_chat_with("look at @");
        if chat.mention_query().is_some() && !chat.mention_matches().is_empty() {
            assert!(chat.handle_key(key(KeyCode::Esc)).is_none());
            assert_eq!(chat.input, "look at ");
        }

        // Ctrl+R history search.
        let mut chat = busy_chat_with("draft");
        chat.handle_key(ctrl('r'));
        assert!(chat.search.is_some());
        let action = chat.handle_key(key(KeyCode::Esc));
        assert!(!matches!(
            action,
            Some(Action::InterruptTurn | Action::InterruptAndSend { .. })
        ));
        assert!(chat.search.is_none());
    }

    #[test]
    fn update_interrupt_and_send_keeps_queued_prompts_paused_and_visible() {
        let mut chat = busy_chat_with("");
        chat.queued_prompts.push_back("later".to_string());
        chat.turns.push(Turn::Queued("later".to_string()));
        chat.update(&Action::InterruptAndSend {
            prompt: "now".to_string(),
        });
        assert!(chat.queued_prompts_paused);
        assert_eq!(chat.queued_prompts.len(), 1);
        assert!(chat
            .turns
            .iter()
            .any(|t| matches!(t, Turn::Queued(text) if text == "later")));
        // A paused queue is not drained while idle.
        chat.busy = false;
        assert!(chat.submit_next_queued_prompt().is_none());
    }

    #[test]
    fn begin_interrupt_send_submission_upgrades_marker_and_submits() {
        let mut chat = ChatComponent::default();
        chat.queued_prompts.push_back("later".to_string());
        chat.turns.push(Turn::Queued("later".to_string()));
        chat.turns.push(Turn::Interrupted);
        chat.scroll_back = 4;
        let action = chat.begin_interrupt_send_submission("go\tnow \x1b[31mred".to_string());
        let Action::SubmitPrompt {
            submission_id,
            prompt,
        } = action
        else {
            panic!("expected SubmitPrompt");
        };
        assert_eq!(prompt, "go\tnow \x1b[31mred");
        assert_eq!(chat.pending_submission_id, Some(submission_id));
        assert!(chat.busy);
        assert_eq!(chat.scroll_back, 0);
        assert!(!chat.turns.iter().any(|t| matches!(t, Turn::Interrupted)));
        assert!(matches!(
            chat.turns.as_slice(),
            [Turn::Queued(q), Turn::InterruptedSent(sent), Turn::User(user)]
                if q == "later" && sent == &prompt && user == &prompt
        ));
        assert_eq!(chat.queued_prompts.len(), 1);

        let rendered = render_chat_to_string(&mut chat, 60, 12);
        assert!(rendered.contains(&format!("{} interrupted — sent: go", g("⏹", "[]"))));
        assert!(!rendered.contains('\u{1b}'));
        assert!(!rendered.contains('\t'));
        assert!(rendered.contains("later"));
    }

    #[test]
    fn begin_interrupt_send_submission_without_marker_pushes_one_and_clamps() {
        let mut chat = ChatComponent::default();
        chat.begin_interrupt_send_submission("x".repeat(200));
        assert!(matches!(
            chat.turns.as_slice(),
            [Turn::InterruptedSent(_), Turn::User(_)]
        ));
        let rendered = render_chat_to_string(&mut chat, 40, 24);
        let marker = rendered
            .lines()
            .find(|l| l.contains("interrupted — sent:"))
            .expect("marker row");
        assert!(marker.contains(g("…", "...")), "{marker:?}");
        assert!(rendered.lines().all(|l| l.chars().count() <= 40));
    }

    // ── confirm answers (#1745) ─────────────────────────────────────────────

    fn confirm_render(id: &str, body: &str, pinned: bool) -> Action {
        Action::AgentEvent(Box::new(AgentTurnEvent::ComponentRender {
            session_id: AgentSessionId(Uuid::from_u128(0x1745)),
            component_id: id.into(),
            kind: "confirm".into(),
            props: json!({ "body": body, "pinned": pinned }),
            replace: true,
        }))
    }

    fn answer_result(id: &str, confirmed: bool, result: Result<(), String>) -> Action {
        Action::ComponentAnswerResult {
            component_id: id.into(),
            answer: ComponentAnswer::Confirm(confirmed),
            result,
        }
    }

    fn answer_state(chat: &ChatComponent, id: &str) -> Option<ComponentAnswer> {
        chat.turns
            .iter()
            .chain(chat.pinned.iter())
            .find_map(|turn| match turn {
                Turn::Component {
                    id: cid, resolved, ..
                } if cid == id => Some(resolved.clone()),
                _ => None,
            })
            .expect("confirm mounted")
    }

    fn is_confirm(action: &Option<Action>, id: &str, want: bool) -> bool {
        matches!(
            action,
            Some(Action::ComponentAnswer { component_id, answer })
                if component_id == id && *answer == ComponentAnswer::Confirm(want)
        )
    }

    #[test]
    fn confirm_answer_y_emits_once_and_ignores_repeats_while_in_flight() {
        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("c1", "ship it", false));

        let first = chat.handle_key(key(KeyCode::Char('y')));
        assert!(is_confirm(&first, "c1", true), "{first:?}");
        assert_eq!(answer_state(&chat, "c1"), None);

        assert!(chat.handle_key(key(KeyCode::Char('y'))).is_none());
        assert!(chat.handle_key(key(KeyCode::Char('n'))).is_none());
        assert_eq!(answer_state(&chat, "c1"), None);
        assert!(chat.input.is_empty(), "{:?}", chat.input);
    }

    #[test]
    fn confirm_answer_shift_y_confirms_and_n_declines() {
        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("c1", "ship it", false));
        let shift_y = chat.handle_key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::SHIFT));
        assert!(is_confirm(&shift_y, "c1", true), "{shift_y:?}");

        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("c2", "drop it", false));
        let n = chat.handle_key(key(KeyCode::Char('n')));
        assert!(is_confirm(&n, "c2", false), "{n:?}");
        assert_eq!(answer_state(&chat, "c2"), None);
    }

    #[test]
    fn confirm_answer_ignores_ctrl_y_and_alt_y() {
        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("c1", "ship it", false));
        let ctrl_y = chat.handle_key(ctrl('y'));
        assert!(
            !matches!(ctrl_y, Some(Action::ComponentAnswer { .. })),
            "{ctrl_y:?}"
        );
        let alt_y = chat.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT));
        assert!(
            !matches!(alt_y, Some(Action::ComponentAnswer { .. })),
            "{alt_y:?}"
        );
        assert_eq!(answer_state(&chat, "c1"), None);
        // Neither key put the card in flight: a plain Y still answers it.
        let y = chat.handle_key(key(KeyCode::Char('y')));
        assert!(is_confirm(&y, "c1", true), "{y:?}");
    }

    #[test]
    fn confirm_answer_ok_settles_card_and_releases_y_to_composer() {
        for (confirmed, answer, label) in [
            (true, 'y', format!("{} Confirmed", g("✓", "+"))),
            (false, 'n', format!("{} Declined", g("✗", "x"))),
        ] {
            let mut chat = ChatComponent::default();
            chat.update(&confirm_render("c1", "ship it", false));
            let action = chat.handle_key(key(KeyCode::Char(answer)));
            assert!(is_confirm(&action, "c1", confirmed), "{action:?}");
            chat.scroll_back = 5;

            chat.update(&answer_result("c1", confirmed, Ok(())));
            assert_eq!(
                answer_state(&chat, "c1"),
                Some(ComponentAnswer::Confirm(confirmed))
            );
            assert_eq!(chat.scroll_back, 0);
            let screen = render_chat_to_string(&mut chat, 80, 20);
            assert!(screen.contains(&label), "{screen}");

            assert!(chat.handle_key(key(KeyCode::Char('y'))).is_none());
            assert_eq!(chat.input, "y");
        }
    }

    #[test]
    fn confirm_answer_err_leaves_card_answerable() {
        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("c1", "ship it", false));
        let first = chat.handle_key(key(KeyCode::Char('y')));
        assert!(is_confirm(&first, "c1", true), "{first:?}");
        chat.scroll_back = 3;

        chat.update(&answer_result("c1", true, Err("HTTP 500".into())));
        assert_eq!(answer_state(&chat, "c1"), None);
        assert_eq!(chat.scroll_back, 3);

        let retry = chat.handle_key(key(KeyCode::Char('n')));
        assert!(is_confirm(&retry, "c1", false), "{retry:?}");
    }

    #[test]
    fn confirm_answer_targets_newer_pinned_then_older_inline() {
        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("inline", "older", false));
        chat.update(&confirm_render("pin", "newer", true));

        let first = chat.handle_key(key(KeyCode::Char('y')));
        assert!(is_confirm(&first, "pin", true), "{first:?}");
        chat.update(&answer_result("pin", true, Ok(())));
        assert_eq!(
            answer_state(&chat, "pin"),
            Some(ComponentAnswer::Confirm(true))
        );

        let second = chat.handle_key(key(KeyCode::Char('n')));
        assert!(is_confirm(&second, "inline", false), "{second:?}");
    }

    #[test]
    fn confirm_answer_for_replaced_mount_does_not_settle_replacement() {
        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("c1", "first", false));
        let first = chat.handle_key(key(KeyCode::Char('y')));
        assert!(is_confirm(&first, "c1", true), "{first:?}");

        chat.update(&confirm_render("c1", "second", false));
        chat.update(&answer_result("c1", true, Ok(())));
        assert_eq!(answer_state(&chat, "c1"), None);

        let retry = chat.handle_key(key(KeyCode::Char('n')));
        assert!(is_confirm(&retry, "c1", false), "{retry:?}");
    }

    // ── confirm button focus (#1732) ────────────────────────────────────────

    fn is_any_confirm(action: &Option<Action>) -> bool {
        matches!(action, Some(Action::ComponentAnswer { .. }))
    }

    #[test]
    fn confirm_enter_submits_default_confirm_focus_once() {
        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("c1", "ship it", false));
        assert_eq!(chat.focused_confirm(), Some(("c1".to_string(), true)));

        let enter = chat.handle_key(key(KeyCode::Enter));
        assert!(is_confirm(&enter, "c1", true), "{enter:?}");
        assert_eq!(answer_state(&chat, "c1"), None);

        // In flight: focus keys and Enter no longer drive the card.
        assert!(!is_any_confirm(&chat.handle_key(key(KeyCode::Enter))));
        assert!(chat.handle_key(key(KeyCode::Right)).is_none());
        assert_eq!(chat.focused_confirm(), Some(("c1".to_string(), true)));
    }

    #[test]
    fn confirm_left_right_toggle_focus_and_enter_submits_it() {
        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("c1", "ship it", false));
        assert!(chat.handle_key(key(KeyCode::Right)).is_none());
        assert_eq!(chat.focused_confirm(), Some(("c1".to_string(), false)));
        let decline = chat.handle_key(key(KeyCode::Enter));
        assert!(is_confirm(&decline, "c1", false), "{decline:?}");

        // A failed post leaves the card answerable with its focus kept.
        chat.update(&answer_result("c1", false, Err("HTTP 500".into())));
        assert_eq!(chat.focused_confirm(), Some(("c1".to_string(), false)));
        assert!(chat.handle_key(key(KeyCode::Left)).is_none());
        let confirm = chat.handle_key(key(KeyCode::Enter));
        assert!(is_confirm(&confirm, "c1", true), "{confirm:?}");

        // Left alone also moves focus off the default button.
        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("c2", "drop it", true));
        assert!(chat.handle_key(key(KeyCode::Left)).is_none());
        let pinned = chat.handle_key(key(KeyCode::Enter));
        assert!(is_confirm(&pinned, "c2", false), "{pinned:?}");
    }

    #[test]
    fn confirm_focus_highlights_only_the_focused_button() {
        let props = json!({ "body": "ship it", "confirm_label": "ship", "cancel_label": "hold" });
        let button_style = |focus: Option<CardFocus>, label: &str| {
            component_lines("confirm", &props, 60, focus.as_ref())
                .iter()
                .flat_map(|line| line.spans.iter())
                .find(|span| span.content.contains(label))
                .map(|span| span.style.add_modifier.contains(Modifier::REVERSED))
                .expect("button span")
        };
        assert!(button_style(Some(CardFocus::Confirm(true)), "[Y] ship"));
        assert!(!button_style(Some(CardFocus::Confirm(true)), "[N] hold"));
        assert!(!button_style(Some(CardFocus::Confirm(false)), "[Y] ship"));
        assert!(button_style(Some(CardFocus::Confirm(false)), "[N] hold"));
        assert!(!button_style(None, "[Y] ship"));
        assert!(!button_style(None, "[N] hold"));

        let yes = CardFocus::Confirm(true);
        let row = component_lines("confirm", &props, 60, Some(&yes))
            .into_iter()
            .find(|line| line.to_string().contains("[Y]"))
            .expect("button row");
        assert_eq!(row.to_string(), "  │ [Y] ship  [N] hold");

        // A re-render resets focus to the default button.
        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("c1", "first", false));
        chat.handle_key(key(KeyCode::Right));
        chat.update(&confirm_render("c1", "second", false));
        assert_eq!(chat.focused_confirm(), Some(("c1".to_string(), true)));
    }

    // ── choice cards (#2363) ────────────────────────────────────────────────

    fn choice_lines(props: serde_json::Value, focus: Option<&CardFocus>) -> Vec<Line<'static>> {
        component_lines("choice", &props, 60, focus)
    }

    fn choice_row_text(lines: &[Line], needle: &str) -> String {
        lines
            .iter()
            .find(|line| line.to_string().contains(needle))
            .map(|line| {
                line.spans
                    .iter()
                    .find(|span| span.content.contains(needle))
                    .map(|span| span.content.to_string())
                    .unwrap_or_else(|| line.to_string())
            })
            .unwrap_or_else(|| panic!("missing {needle} in {lines:?}"))
    }

    fn choice_row_reversed(lines: &[Line], needle: &str) -> bool {
        lines
            .iter()
            .find(|line| line.to_string().contains(needle))
            .map(|line| {
                line.spans
                    .iter()
                    .any(|span| span.style.add_modifier.contains(Modifier::REVERSED))
            })
            .unwrap_or(false)
    }

    fn choice_render(id: &str, label: &str, pinned: bool) -> Action {
        Action::AgentEvent(Box::new(AgentTurnEvent::ComponentRender {
            session_id: AgentSessionId(Uuid::from_u128(0x2363)),
            component_id: id.into(),
            kind: "choice".into(),
            props: json!({
                "question": label,
                "pinned": pinned,
                "options": [{
                    "id": "a",
                    "label": label,
                    "description": "detail"
                }]
            }),
            replace: true,
        }))
    }

    /// Whether the cells that draw `needle` are reverse-video. `None` when
    /// the label is not on screen.
    fn choice_needle_reversed(chat: &mut ChatComponent, needle: &str) -> Option<bool> {
        let backend = ratatui::backend::TestBackend::new(80, 36);
        let mut terminal = ratatui::Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| chat.draw(frame, frame.area()))
            .expect("draw chat");
        let buf = terminal.backend().buffer();
        for y in buf.area.top()..buf.area.bottom() {
            let cells: Vec<_> = (buf.area.left()..buf.area.right())
                .filter_map(|x| buf.cell((x, y)))
                .collect();
            let row: String = cells.iter().map(|cell| cell.symbol()).collect();
            if let Some(start) = row.find(needle) {
                let start_cells = row[..start].chars().count();
                let needle_cells = needle.chars().count();
                return Some(
                    cells[start_cells..start_cells + needle_cells]
                        .iter()
                        .any(|cell| cell.modifier.contains(Modifier::REVERSED)),
                );
            }
        }
        None
    }

    #[test]
    fn choice_single_renders_numbered_rows_with_description() {
        let props = json!({
            "question": "Ship?",
            "options": [
                {"id": "ship", "label": "Ship it", "description": "deploy"},
                {"id": "hold", "label": "Hold", "description": ""},
                {"id": "", "label": "skip empty id"},
                {"id": "blank", "label": ""},
                {"id": "plain", "label": "Plain"},
                {"id": "bad", "label": "Bad\u{1b}label", "description": "x\ty"}
            ]
        });
        let lines = choice_lines(props, None);
        let header = lines[0].to_string();
        assert!(header.contains("Ship?"), "{header}");
        assert_eq!(choice_row_text(&lines, "Ship it"), "1 Ship it — deploy");
        assert_eq!(choice_row_text(&lines, "Hold"), "2 Hold");
        assert_eq!(choice_row_text(&lines, "Plain"), "3 Plain");
        assert_eq!(choice_row_text(&lines, "Bad"), "4 Badlabel — x    y");
        assert!(!lines
            .iter()
            .any(|line| line.to_string().contains("skip empty id")));
        assert!(!lines.iter().any(|line| line.to_string().contains("blank")));
        assert!(!choice_row_reversed(&lines, "1 Ship it"));
    }

    #[test]
    fn choice_multi_renders_checked_and_unchecked_boxes() {
        let mut toggled = std::collections::BTreeSet::new();
        toggled.insert(0);
        toggled.insert(2);
        let focus = CardFocus::Choice(ChoiceCursor { row: 2, toggled });
        let props = json!({
            "question": "Pick",
            "multi": true,
            "options": [
                {"id": "a", "label": "Alpha", "description": "first"},
                {"id": "b", "label": "Beta"},
                {"id": "c", "label": "Gamma"}
            ]
        });
        let lines = choice_lines(props, Some(&focus));
        assert_eq!(choice_row_text(&lines, "Alpha"), "1 [x] Alpha — first");
        assert_eq!(choice_row_text(&lines, "Beta"), "2 [ ] Beta");
        assert_eq!(choice_row_text(&lines, "Gamma"), "3 [x] Gamma");
        assert!(!choice_row_reversed(&lines, "Alpha"));
        assert!(!choice_row_reversed(&lines, "Beta"));
        assert!(choice_row_reversed(&lines, "Gamma"));
    }

    #[test]
    fn choice_allow_other_renders_o_other_row() {
        let focus = CardFocus::Choice(ChoiceCursor {
            row: 2,
            ..ChoiceCursor::default()
        });
        let props = json!({
            "question": "Pick",
            "multi": true,
            "allow_other": true,
            "options": [
                {"id": "a", "label": "Alpha"},
                {"id": "b", "label": "Beta"}
            ]
        });
        let lines = choice_lines(props, Some(&focus));
        assert_eq!(choice_row_text(&lines, "Alpha"), "1 [ ] Alpha");
        assert_eq!(choice_row_text(&lines, "Beta"), "2 [ ] Beta");
        assert_eq!(choice_row_text(&lines, "other"), "o other");
        assert!(choice_row_reversed(&lines, "o other"));
        assert!(!choice_row_reversed(&lines, "Alpha"));
        let other = choice_row_text(&lines, "other");
        assert!(!other.contains('['), "{other}");
    }

    #[test]
    fn choice_options_past_nine_omit_the_digit_key() {
        let options: Vec<_> = (1..=11)
            .map(|index| json!({"id": format!("id{index}"), "label": format!("Opt{index}")}))
            .collect();
        let props = json!({ "question": "Many", "options": options });
        let lines = choice_lines(props, None);
        let joined = lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("1 Opt1"), "{joined}");
        assert!(joined.contains("9 Opt9"), "{joined}");
        assert!(joined.contains("  Opt10"), "{joined}");
        assert!(joined.contains("  Opt11"), "{joined}");
        assert!(!joined.contains("10 Opt10"), "{joined}");
        assert!(!joined.contains("11 Opt11"), "{joined}");
        assert!(!lines.iter().any(|line| line
            .spans
            .iter()
            .any(|span| span.style.add_modifier.contains(Modifier::REVERSED))));
    }

    #[test]
    fn choice_reversed_highlight_follows_cursor_row() {
        let props = json!({
            "title": "Title wins",
            "question": "Question loses",
            "options": [
                {"id": "a", "label": "Alpha"},
                {"id": "b", "label": "Beta", "description": "second"}
            ]
        });
        let focus = CardFocus::Choice(ChoiceCursor {
            row: 1,
            ..ChoiceCursor::default()
        });
        let lines = choice_lines(props, Some(&focus));
        let header = lines[0].to_string();
        assert!(header.contains("Title wins"), "{header}");
        assert!(!header.contains("Question loses"), "{header}");
        assert_eq!(choice_row_text(&lines, "Alpha"), "1 Alpha");
        assert_eq!(choice_row_text(&lines, "Beta"), "2 Beta — second");
        assert!(!choice_row_reversed(&lines, "Alpha"));
        assert!(choice_row_reversed(&lines, "Beta"));

        let confirm = CardFocus::Confirm(true);
        let plain = choice_lines(
            json!({
                "question": "Pick",
                "options": [{"id": "a", "label": "Alpha"}, {"id": "b", "label": "Beta"}]
            }),
            Some(&confirm),
        );
        assert!(!plain.iter().any(|line| line
            .spans
            .iter()
            .any(|span| span.style.add_modifier.contains(Modifier::REVERSED))));
    }

    #[test]
    fn choice_focus_tracks_newest_inline_and_pinned_card() {
        let mut chat = ChatComponent::default();
        chat.update(&choice_render("older", "Older", false));
        chat.choice_cursor.insert(
            "older".into(),
            ChoiceCursor {
                row: 1,
                ..ChoiceCursor::default()
            },
        );
        assert_eq!(
            chat.focused_choice(),
            Some((
                "older".into(),
                ChoiceCursor {
                    row: 1,
                    ..ChoiceCursor::default()
                }
            ))
        );
        assert_eq!(choice_needle_reversed(&mut chat, "1 Older"), Some(false));

        chat.update(&choice_render("pin", "Pinned", true));
        assert_eq!(
            chat.focused_choice(),
            Some(("pin".into(), ChoiceCursor::default()))
        );
        assert_eq!(choice_needle_reversed(&mut chat, "1 Older"), Some(false));
        assert_eq!(choice_needle_reversed(&mut chat, "1 Pinned"), Some(true));

        chat.update(&choice_render("latest", "Latest", false));
        assert_eq!(
            chat.focused_choice(),
            Some(("latest".into(), ChoiceCursor::default()))
        );
        assert_eq!(choice_needle_reversed(&mut chat, "1 Pinned"), Some(false));
        assert_eq!(choice_needle_reversed(&mut chat, "1 Latest"), Some(true));
        assert_eq!(choice_needle_reversed(&mut chat, "1 Older"), Some(false));

        chat.choice_cursor.insert(
            "latest".into(),
            ChoiceCursor {
                row: 1,
                ..ChoiceCursor::default()
            },
        );
        chat.update(&choice_render("latest", "Latest", false));
        assert_eq!(
            chat.focused_choice(),
            Some(("latest".into(), ChoiceCursor::default()))
        );
        assert!(!chat.choice_cursor.contains_key("latest"));

        chat.update(&confirm_render("c-new", "really?", false));
        assert_eq!(chat.focused_choice(), None);
        assert_eq!(chat.focused_confirm(), Some(("c-new".into(), true)));
        assert_eq!(choice_needle_reversed(&mut chat, "1 Latest"), Some(false));

        chat.update(&Action::AgentEvent(Box::new(
            AgentTurnEvent::ComponentUnmount {
                session_id: AgentSessionId(Uuid::from_u128(0x2363)),
                component_id: "older".into(),
            },
        )));
        assert!(!chat.choice_cursor.contains_key("older"));
        assert!(chat.focused_choice().is_none());
    }

    #[test]
    fn confirm_answered_releases_left_right_enter() {
        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("c1", "ship it", false));
        let enter = chat.handle_key(key(KeyCode::Enter));
        assert!(is_confirm(&enter, "c1", true), "{enter:?}");
        chat.update(&answer_result("c1", true, Ok(())));
        assert_eq!(
            answer_state(&chat, "c1"),
            Some(ComponentAnswer::Confirm(true))
        );
        assert_eq!(chat.focused_confirm(), None);

        for code in [KeyCode::Left, KeyCode::Right, KeyCode::Enter] {
            assert!(!is_any_confirm(&chat.handle_key(key(code))), "{code:?}");
        }
        assert_eq!(
            answer_state(&chat, "c1"),
            Some(ComponentAnswer::Confirm(true))
        );
    }

    #[test]
    fn confirm_keys_keep_composer_behavior_when_draft_is_present() {
        let mut chat = ChatComponent::default();
        chat.update(&confirm_render("c1", "ship it", false));
        chat.input = "hello".into();

        assert!(chat.handle_key(key(KeyCode::Left)).is_none());
        assert_eq!(chat.cursor, Some(4));
        assert_eq!(chat.focused_confirm(), Some(("c1".to_string(), true)));
        assert!(!is_any_confirm(&chat.handle_key(key(KeyCode::Enter))));
        assert_eq!(answer_state(&chat, "c1"), None);
    }

    // ── choice answers (#2364) ──────────────────────────────────────────────

    fn choice_card(id: &str, props: serde_json::Value) -> Action {
        Action::AgentEvent(Box::new(AgentTurnEvent::ComponentRender {
            session_id: AgentSessionId(Uuid::from_u128(0x2364)),
            component_id: id.into(),
            kind: "choice".into(),
            props,
            replace: true,
        }))
    }

    fn choice_props(
        question: &str,
        rows: &[(&str, &str)],
        multi: bool,
        allow_other: bool,
    ) -> serde_json::Value {
        let options: Vec<_> = rows
            .iter()
            .map(|(id, label)| json!({"id": id, "label": label}))
            .collect();
        json!({
            "question": question,
            "options": options,
            "multi": multi,
            "allow_other": allow_other
        })
    }

    fn choice_result(
        id: &str,
        selected: &[&str],
        other: Option<&str>,
        result: Result<(), String>,
    ) -> Action {
        Action::ComponentAnswerResult {
            component_id: id.into(),
            answer: ComponentAnswer::Choice {
                selected: selected.iter().map(|id| (*id).to_string()).collect(),
                other: other.map(str::to_string),
            },
            result,
        }
    }

    fn is_choice(
        action: &Option<Action>,
        id: &str,
        selected: &[&str],
        other: Option<&str>,
    ) -> bool {
        let Some(Action::ComponentAnswer {
            component_id,
            answer,
        }) = action
        else {
            return false;
        };
        let ComponentAnswer::Choice {
            selected: got,
            other: got_other,
        } = answer
        else {
            return false;
        };
        component_id == id
            && got.iter().map(String::as_str).eq(selected.iter().copied())
            && got_other.as_deref() == other
    }

    #[test]
    fn choice_digit_pick_dedupes_in_flight_and_settles_to_label() {
        let props = choice_props(
            "Deploy where?",
            &[("prod", "Production"), ("stage", "Staging")],
            false,
            false,
        );
        assert_eq!(
            choice_summary(&props, &["nope".into(), "prod".into()], Some("x")),
            "→ nope, Production, x"
        );
        let mut chat = ChatComponent::default();
        chat.update(&choice_card("env", props));
        let first = chat.handle_key(key(KeyCode::Char('1')));
        assert!(is_choice(&first, "env", &["prod"], None), "{first:?}");
        let repeat = chat.handle_key(key(KeyCode::Char('1')));
        assert!(
            !matches!(repeat, Some(Action::ComponentAnswer { .. })),
            "{repeat:?}"
        );
        assert_eq!(chat.input, "1");
        assert_eq!(answer_state(&chat, "env"), None);
        chat.scroll_back = 6;
        chat.update(&choice_result("env", &["prod"], None, Ok(())));
        assert_eq!(chat.scroll_back, 0);
        let screen = render_chat_to_string(&mut chat, 80, 24);
        assert!(
            screen.contains("→ Production")
                && screen.contains("Deploy where?")
                && !screen.contains("Staging"),
            "{screen}"
        );
        assert!(render_chat_row_colors(&mut chat, 80, 24, "→ Production").contains(&theme::GREEN));
    }

    #[test]
    fn choice_arrows_move_row_and_enter_submits_it() {
        let mut chat = ChatComponent::default();
        chat.update(&choice_card(
            "env",
            choice_props(
                "Pick",
                &[("a", "Alpha"), ("b", "Beta"), ("c", "Gamma")],
                false,
                false,
            ),
        ));
        assert!(chat.handle_key(key(KeyCode::Down)).is_none());
        assert!(chat.handle_key(key(KeyCode::Down)).is_none());
        assert!(chat.handle_key(key(KeyCode::Up)).is_none());
        assert_eq!(chat.focused_choice().unwrap().1.row, 1);
        let enter = chat.handle_key(key(KeyCode::Enter));
        assert!(is_choice(&enter, "env", &["b"], None), "{enter:?}");
        assert!(chat.handle_key(key(KeyCode::Enter)).is_none());
        assert_eq!(answer_state(&chat, "env"), None);
    }

    #[test]
    fn choice_multi_digit_and_space_toggle_until_enter() {
        let mut chat = ChatComponent::default();
        chat.update(&choice_card(
            "pick",
            choice_props(
                "Pick any",
                &[("a", "Alpha"), ("b", "Beta"), ("c", "Gamma")],
                true,
                false,
            ),
        ));
        assert!(chat.handle_key(key(KeyCode::Char('1'))).is_none());
        assert!(chat
            .handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::SHIFT))
            .is_none());
        assert!(chat
            .handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::SHIFT))
            .is_none());
        assert_eq!(
            chat.focused_choice()
                .unwrap()
                .1
                .toggled
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![0]
        );
        assert!(chat.handle_key(key(KeyCode::Char('3'))).is_none());
        let enter = chat.handle_key(key(KeyCode::Enter));
        assert!(is_choice(&enter, "pick", &["a", "c"], None), "{enter:?}");
    }

    #[test]
    fn choice_other_submits_trimmed_text_restores_draft_and_settles() {
        let mut chat = ChatComponent::default();
        chat.update(&choice_card(
            "where",
            choice_props("Where?", &[("a", "Alpha")], false, true),
        ));
        assert!(chat.handle_key(key(KeyCode::Char('o'))).is_none());
        assert_eq!(chat.focused_choice().unwrap().1.row, 1);
        assert!(chat.handle_key(key(KeyCode::Enter)).is_none());
        chat.input = "   ".into();
        assert!(chat.choice_key(key(KeyCode::Enter)).is_none());
        assert_eq!(chat.input, "   ");
        chat.input.clear();
        type_chars(&mut chat, "  lab bench  ");
        let submit = chat.handle_key(key(KeyCode::Enter));
        assert!(
            is_choice(&submit, "where", &[], Some("lab bench")),
            "{submit:?}"
        );
        assert!(chat.input.is_empty(), "{:?}", chat.input);
        chat.scroll_back = 4;
        chat.update(&choice_result(
            "where",
            &[],
            Some("lab bench"),
            Err("HTTP 500".into()),
        ));
        assert_eq!(answer_state(&chat, "where"), None);
        assert_eq!(chat.scroll_back, 4);
        assert_eq!(chat.input, "lab bench");
        let retry = chat.handle_key(key(KeyCode::Enter));
        assert!(
            is_choice(&retry, "where", &[], Some("lab bench")),
            "{retry:?}"
        );
        chat.update(&choice_result("where", &[], Some("lab bench"), Ok(())));
        assert_eq!(chat.scroll_back, 0);
        let screen = render_chat_to_string(&mut chat, 80, 24);
        assert!(
            screen.contains("→ lab bench") && screen.contains("Where?"),
            "{screen}"
        );
    }

    #[test]
    fn choice_keys_keep_composer_behavior_when_draft_is_present() {
        let mut chat = ChatComponent::default();
        chat.update(&choice_card(
            "env",
            choice_props(
                "Deploy where?",
                &[("prod", "Production"), ("stage", "Staging")],
                false,
                false,
            ),
        ));
        chat.input = "note".into();
        assert!(chat.handle_key(key(KeyCode::Char('1'))).is_none());
        assert_eq!(chat.input, "note1");
        assert!(chat.handle_key(key(KeyCode::Up)).is_none());
        assert!(chat.handle_key(key(KeyCode::Down)).is_none());
        assert_eq!(chat.focused_choice().unwrap().1.row, 0);
        let enter = chat.handle_key(key(KeyCode::Enter));
        assert!(
            !matches!(enter, Some(Action::ComponentAnswer { .. })),
            "{enter:?}"
        );
        assert_eq!(answer_state(&chat, "env"), None);
        chat.dictation.phase = DictationPhase::Recording;
        chat.input.clear();
        assert!(chat.choice_key(key(KeyCode::Char('1'))).is_none());
        assert_eq!(answer_state(&chat, "env"), None);
    }
}
