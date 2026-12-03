//! Room-turn tools (team-platform P4; guarded HQ device actions #526).
//!
//! Built per room turn by `spawn_room_agent_turn` and handed to the runtime
//! through the opaque `AgentRuntime::admit_room_turn_tools` handle, so each tool is bound to its own
//! room, agent, thread root, and run — the model never names a room. Local
//! rooms only: federated threads are not writable yet.
//!
//! Every Local turn gets the two thread-voice tools:
//!
//! - `room_post_update { text }` posts a progress line into the run's thread
//!   and makes it the card summary. Bounded per run.
//! - `room_ask { question }` posts the question into the run's thread, parks
//!   the run in `AwaitingReply`, and ends the turn. The next human reply in
//!   that thread convenes the same `(room, agent)` session again; no in-memory
//!   wait is held, so a daemon restart cannot lose the question.
//!
//! The device actions exist only when the room's binding grants the matching
//! capability ([`granted_device_tools`]); each re-checks that grant on every
//! call. A reason is required, each binding has a daily cap and a cooldown per
//! capability, and every attempt — allowed or refused — is written to room
//! history and to the append-only device action log. The remote commands are
//! fixed constants: nothing the model supplies ever reaches a shell.
//!
//! - `studio_comfyui_restart { reason, force? }` restarts ComfyUI on the Mac
//!   Studio, then polls `/system_stats` there until it answers.
//! - `rail_kill_switch { state, reason }` turns the posting rail's stop on or
//!   off, and refuses to clear a stop HQ did not write.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ocean_core::RoomParticipantKind;
use ocean_runtime::{AgentTool, AgentToolResult, SharedTool};
use serde_json::{json, Value};

use crate::persistent_rooms::{append_authorized_room_agent_reply, publish_room_wake, with_rooms};
use crate::room_agent_authority::{self, RoomAgentAdmission};
use crate::room_agent_runs::RunTracker;
use crate::AppState;
use ocean_agent_sdk::AgentSessionId;
use ocean_store::RoomStore;
use tokio_util::sync::CancellationToken;

/// Most progress posts one run may make.
pub(crate) const MAX_UPDATES_PER_RUN: u32 = 12;
/// Longest post or question (characters).
pub(crate) const MAX_POST_CHARS: usize = 2000;

/// Capability names as they appear on a binding's `room_capability_grants`
/// (#526). The grant path is the one every room capability uses; these add no
/// second route.
pub(crate) const COMFYUI_RESTART_CAPABILITY: &str = "studio_comfyui_restart";
pub(crate) const RAIL_KILL_SWITCH_CAPABILITY: &str = "rail_kill_switch";

/// Device actions one binding may take per UTC day, per capability.
pub(crate) const DEVICE_DAILY_CAP: u32 = 3;
/// Minimum time between two device actions on one binding, per capability.
pub(crate) const DEVICE_COOLDOWN: Duration = Duration::from_secs(15 * 60);
/// Longest reason a model may give (characters).
pub(crate) const MAX_REASON_CHARS: usize = 400;
/// Per-command ceiling on the `ssh` leg of a device action.
pub(crate) const DEVICE_SSH_TIMEOUT: Duration = Duration::from_secs(20);
/// How long to wait for ComfyUI to answer after a restart.
pub(crate) const COMFYUI_READY_TIMEOUT: Duration = Duration::from_secs(90);
/// Pause between the `/system_stats` polls.
pub(crate) const COMFYUI_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Longest stdout kept from a device command (bytes).
pub(crate) const MAX_DEVICE_OUTPUT_BYTES: usize = 4_096;

/// The Studio's `ssh` host alias and the ComfyUI API as reachable from there.
pub(crate) const STUDIO_HOST: &str = "rt-studio";
/// The rail machine's `ssh` host alias and the supervisor stop file.
pub(crate) const RAIL_HOST: &str = "adb-rail";
pub(crate) const RAIL_PAUSE_PATH: &str = "/Users/Shared/adb-rail-supervisor/PAUSE";

/// The fixed restart command, run on the Studio. Nothing in it is agent-supplied.
pub(crate) const COMFYUI_RESTART_COMMAND: &str =
    "launchctl kickstart -k gui/$(id -u)/com.risingtides.comfyui";
/// The fixed ComfyUI status probe, run on the Studio.
pub(crate) const COMFYUI_STATS_COMMAND: &str =
    "curl -fsS --max-time 5 http://127.0.0.1:8188/system_stats";
/// The fixed queue probe, run on the Studio before any restart.
pub(crate) const COMFYUI_QUEUE_COMMAND: &str = "curl -fsS --max-time 5 http://127.0.0.1:8188/queue";

/// The marker that makes a stop file HQ's own. Only a PAUSE whose first line
/// carries it may be removed by `rail_kill_switch`; any other stop names who
/// must clear it.
pub(crate) const HQ_PAUSE_PREFIX: &str = "hq: ";

/// `(room, agent, capability, utc_day) -> actions taken`. Process-local: a
/// daemon restart resets the cap, which only ever loosens it for the rest of
/// that UTC day. The durable record is the device action log.
static DEVICE_DAILY_COUNTS: LazyLock<
    Mutex<std::collections::HashMap<(String, String, String, u32), u32>>,
> = LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// `(room, agent, capability) -> last action`. Same lifetime as the daily cap.
static DEVICE_LAST_ACTION: LazyLock<
    Mutex<std::collections::HashMap<(String, String, String), Instant>>,
> = LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// Which guarded device actions this binding's room granted.
///
/// A grant is honored only when the live binding still carries it at this
/// turn's generation: re-authorization without the grant bumps the generation
/// and the admitted turn loses authority as usual. The operator's grant and
/// the package's request must both name the capability (the store's own
/// intersection, [`RoomAgentBinding::effective_capabilities`]).
pub(crate) fn granted_device_tools(binding: &RoomTurnBinding) -> Vec<SharedTool> {
    let granted = granted_device_capabilities(binding);
    let mut tools = Vec::new();
    if granted.iter().any(|c| c == COMFYUI_RESTART_CAPABILITY) {
        tools.push(Arc::new(StudioComfyuiRestartTool {
            binding: binding.clone(),
        }) as SharedTool);
    }
    if granted.iter().any(|c| c == RAIL_KILL_SWITCH_CAPABILITY) {
        tools.push(Arc::new(RailKillSwitchTool {
            binding: binding.clone(),
        }) as SharedTool);
    }
    tools
}

/// The device capabilities on this admission, per the store's intersection.
/// `None` when the binding is no longer current at this generation.
pub(crate) fn granted_device_capabilities(binding: &RoomTurnBinding) -> Vec<String> {
    with_rooms(&binding.state, |store| {
        granted_device_capabilities_on(store, &binding.admission)
    })
    .unwrap_or_default()
}

fn granted_device_capabilities_on(
    store: &mut ocean_store::SqliteRoomStore,
    admission: &RoomAgentAdmission,
) -> Option<Vec<String>> {
    let live = room_agent_authority::current_binding_on(
        store,
        &admission.room,
        &admission.agent_member_id,
        admission.generation,
    )
    .ok()??;
    Some(
        live.effective_capabilities()
            .into_iter()
            .filter(|capability| {
                capability == COMFYUI_RESTART_CAPABILITY
                    || capability == RAIL_KILL_SWITCH_CAPABILITY
            })
            .collect(),
    )
}

/// Everything a room tool is bound to.
#[derive(Clone)]
pub(crate) struct RoomTurnBinding {
    pub(crate) state: AppState,
    pub(crate) admission: RoomAgentAdmission,
    pub(crate) session_id: AgentSessionId,
    pub(crate) cancel: CancellationToken,
    pub(crate) thread_root: u64,
    pub(crate) tracker: Arc<Mutex<RunTracker>>,
}

impl RoomTurnBinding {
    fn with_tracker<T>(&self, f: impl FnOnce(&mut RunTracker) -> T) -> T {
        let mut guard = match self.tracker.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        f(&mut guard)
    }

    /// Post `body` as the agent into the run's thread.
    fn post(&self, body: &str) -> Result<u64, String> {
        append_authorized_room_agent_reply(
            &self.state,
            &self.admission,
            body,
            Some(self.thread_root),
            self.session_id,
            &self.cancel,
        )
        .map(|m| m.seq)
        .map_err(|_| "could not post to the room".to_string())
    }
}

/// The two room tools for one turn.
pub(crate) fn room_turn_tools(binding: RoomTurnBinding) -> Vec<SharedTool> {
    vec![
        Arc::new(RoomPostUpdateTool {
            binding: binding.clone(),
            posted: AtomicU32::new(0),
        }),
        Arc::new(RoomAskTool { binding }),
    ]
}

/// Validate a model-supplied post body.
pub(crate) fn post_text(args: &Value, key: &str) -> Result<String, String> {
    let text = args
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if text.is_empty() {
        return Err(format!("`{key}` is required"));
    }
    if text.chars().count() > MAX_POST_CHARS {
        return Err(format!(
            "`{key}` is longer than {MAX_POST_CHARS} characters"
        ));
    }
    Ok(text.to_string())
}

// ---- guarded device actions (#526) ------------------------------------------

/// The model's reason for a device action: required, trimmed, bounded, and
/// reduced to one line so it can ride a stop file's first line and a log row.
pub(crate) fn device_reason(args: &Value) -> Result<String, String> {
    let raw = args
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if raw.is_empty() {
        return Err("`reason` is required: say what is wrong and why this action".to_string());
    }
    if raw.chars().count() > MAX_REASON_CHARS {
        return Err(format!(
            "`reason` is longer than {MAX_REASON_CHARS} characters"
        ));
    }
    let one_line: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    Ok(one_line.trim().to_string())
}

/// `force` must be the boolean `true`; anything else is false.
fn force_flag(args: &Value) -> bool {
    args.get("force").and_then(Value::as_bool) == Some(true)
}

/// The audit key for a device capability's daily cap and cooldown.
fn device_budget_key(binding: &RoomTurnBinding, capability: &str) -> (String, String, String) {
    (
        binding.admission.room.as_str().to_string(),
        binding.admission.agent_member_id.clone(),
        capability.to_string(),
    )
}

fn utc_day() -> u32 {
    chrono::Datelike::num_days_from_ce(&chrono::Utc::now()) as u32
}

/// Why a device action did not go ahead at the budget.
#[derive(Debug, PartialEq, Eq)]
enum DeviceBudget {
    /// Cleared; nothing reserved yet (reserved only once the action runs).
    Ok,
    OverCap,
    CoolingDown {
        secs: u64,
    },
}

/// Check this binding's daily cap and cooldown for one capability. Read-only:
/// the count and timestamp advance only when the action actually runs
/// ([`record_device_action`]), so a refused call never spends the allowance.
fn check_device_budget(binding: &RoomTurnBinding, capability: &str) -> DeviceBudget {
    let key = device_budget_key(binding, capability);
    let day = utc_day();
    if let Ok(counts) = DEVICE_DAILY_COUNTS.lock() {
        if counts
            .get(&(key.0.clone(), key.1.clone(), key.2.clone(), day))
            .is_some_and(|used| *used >= DEVICE_DAILY_CAP)
        {
            return DeviceBudget::OverCap;
        }
    }
    if let Ok(last) = DEVICE_LAST_ACTION.lock() {
        if let Some(at) = last.get(&key) {
            let elapsed = at.elapsed();
            if elapsed < DEVICE_COOLDOWN {
                return DeviceBudget::CoolingDown {
                    secs: (DEVICE_COOLDOWN - elapsed).as_secs() + 1,
                };
            }
        }
    }
    DeviceBudget::Ok
}

/// Charge one action against the binding's cap and restart its cooldown.
/// Called once per action that reached the device, whatever the device did.
fn record_device_action(binding: &RoomTurnBinding, capability: &str) {
    let key = device_budget_key(binding, capability);
    let day = utc_day();
    if let Ok(mut counts) = DEVICE_DAILY_COUNTS.lock() {
        *counts.entry((key.0, key.1, key.2, day)).or_insert(0) += 1;
    }
    if let Ok(mut last) = DEVICE_LAST_ACTION.lock() {
        last.insert(device_budget_key(binding, capability), Instant::now());
    }
}

/// The rail ledger side-log: one JSON line per HQ kill-switch flip, where the
/// rail's own reports look. The rail's `run.sh` prints `PAUSED <reason>` on
/// each paused cycle; this is the durable counterpart for a flip HQ made.
pub(crate) fn rail_side_log_path() -> std::path::PathBuf {
    ocean_agent::config_dir_from_env().join("rail-kill-switch.jsonl")
}

/// The append-only device action log: one JSON line per attempt.
pub(crate) fn device_action_log_path() -> std::path::PathBuf {
    ocean_agent::config_dir_from_env().join("device-actions.jsonl")
}

/// Append one line to an append-only log, creating it and its parent. A write
/// failure is reported, never fatal to the action's result.
fn append_jsonl(path: &std::path::Path, line: &Value) -> Result<(), std::io::Error> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(format!("{line}\n").as_bytes())
}

/// The text of a stop file, or `None` when it is absent. Mirrors the rail's
/// own fail-safe: anything present but unreadable counts as a stop, named so.
fn read_pause_text(raw: &str) -> Option<RailPauseState> {
    let trimmed = raw.trim_end();
    if trimmed.is_empty() || trimmed == "__ABSENT__" {
        return None;
    }
    Some(RailPauseState::Present {
        first_line: trimmed.lines().next().unwrap_or_default().to_string(),
    })
}

/// What the rail's stop file holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RailPauseState {
    Absent,
    Present { first_line: String },
}

impl RailPauseState {
    fn is_hqs(&self) -> bool {
        matches!(self, Self::Present { first_line } if first_line.starts_with(HQ_PAUSE_PREFIX))
    }

    fn who_must_clear(&self) -> String {
        match self {
            // The first line is the reason someone chose; the rail prints it too.
            Self::Present { first_line } => {
                let author = first_line.split(':').next().unwrap_or_default().trim();
                if author.is_empty() {
                    "whoever wrote the stop".to_string()
                } else {
                    format!("the one who set the stop ({author})")
                }
            }
            Self::Absent => String::new(),
        }
    }
}

/// Build the stop file body HQ writes: the reason on the first line, tagged as
/// HQ's, with the room and the seq of the request that asked for it.
pub(crate) fn hq_pause_body(reason: &str, room: &str, seq: u64) -> String {
    format!("{HQ_PAUSE_PREFIX}{reason} ({room}#{seq})\n")
}

/// The one fixed `ssh` invocation a device action makes. Resolved through
/// `PATH` (never a shell), with the remote command a constant and the only
/// variable part the stop-file body, which is written over stdin so no
/// model-supplied byte is ever parsed by a shell.
async fn ssh_to(
    host: &str,
    command: &str,
    stdin_body: Option<&str>,
) -> Result<String, DeviceRunError> {
    let mut cmd = tokio::process::Command::new("ssh");
    cmd.arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg("ConnectTimeout=10")
        .arg(host)
        .arg(command);
    cmd.stdin(if stdin_body.is_some() {
        std::process::Stdio::piped()
    } else {
        std::process::Stdio::null()
    });
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    cmd.kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|_| DeviceRunError::Unreachable("ssh could not be started".into()))?;
    if let Some(body) = stdin_body {
        use tokio::io::AsyncWriteExt;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(body.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }
    }
    let output = match tokio::time::timeout(DEVICE_SSH_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => return Err(DeviceRunError::Unreachable("ssh failed".into())),
        Err(_) => return Err(DeviceRunError::Unreachable("ssh timed out".into())),
    };
    if !output.status.success() {
        let stderr: String =
            String::from_utf8_lossy(&output.stderr[..output.stderr.len().min(400)])
                .trim()
                .to_string();
        return Err(DeviceRunError::Remote(format!(
            "exit {}{}",
            output.status.code().unwrap_or(-1),
            if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            }
        )));
    }
    let stdout =
        String::from_utf8_lossy(&output.stdout[..output.stdout.len().min(MAX_DEVICE_OUTPUT_BYTES)]);
    Ok(stdout.trim().to_string())
}

/// Why a device command did not do what was asked.
#[derive(Debug)]
enum DeviceRunError {
    Unreachable(String),
    Remote(String),
}

impl std::fmt::Display for DeviceRunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(why) => write!(f, "{why}"),
            Self::Remote(why) => write!(f, "the device refused: {why}"),
        }
    }
}

/// Run the fixed queue probe and report whether a render is running. A `Remote`
/// error means the Studio answered but ComfyUI's API did not (down, starting,
/// or not JSON) — the state a restart is for; `Unreachable` means the Studio
/// itself could not be reached, which a restart cannot fix.
async fn comfyui_running() -> Result<bool, DeviceRunError> {
    let raw = ssh_to(STUDIO_HOST, COMFYUI_QUEUE_COMMAND, None).await?;
    let queue: Value = serde_json::from_str(&raw)
        .map_err(|_| DeviceRunError::Remote("the queue answer was not JSON".into()))?;
    Ok(queue
        .get("queue_running")
        .and_then(Value::as_array)
        .is_some_and(|running| !running.is_empty()))
}

/// The pre-check's answer: a render is running, nothing is, or ComfyUI's API
/// cannot be asked at all.
#[derive(Debug)]
enum QueueCheck {
    Running,
    Idle,
    /// The Studio is reachable but its ComfyUI API is not answering.
    ApiDown,
}

/// Poll ComfyUI's `/system_stats` on the Studio until it answers or the
/// timeout passes. `Ok(true)` = answering, `Ok(false)` = never answered.
async fn wait_for_comfyui() -> Result<bool, DeviceRunError> {
    let deadline = Instant::now() + COMFYUI_READY_TIMEOUT;
    loop {
        match ssh_to(STUDIO_HOST, COMFYUI_STATS_COMMAND, None).await {
            Ok(_) => return Ok(true),
            Err(DeviceRunError::Remote(_)) => {}
            Err(error) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(COMFYUI_POLL_INTERVAL).await;
    }
}

/// The stop file's state on the rail machine.
async fn rail_pause_state() -> Result<RailPauseState, DeviceRunError> {
    // The fixed probe. `cat` prints the file when present; when absent the
    // `||` prints the sentinel and the command still succeeds. A present but
    // unreadable file fails the command, which reads as a stop (fail-safe).
    let probe = format!(
        "if [ -e {p} ] || [ -L {p} ]; then cat {p} || echo __UNREADABLE__; else echo __ABSENT__; fi",
        p = RAIL_PAUSE_PATH
    );
    let raw = ssh_to(RAIL_HOST, &probe, None).await?;
    // The sentinel is the one successful answer that means "no stop file";
    // anything else present but unreadable still reads as a stop (fail-safe).
    if raw.trim() == "__ABSENT__" {
        return Ok(RailPauseState::Absent);
    }
    Ok(read_pause_text(&raw).unwrap_or(RailPauseState::Present {
        first_line: "(unreadable)".to_string(),
    }))
}

/// Re-check this turn's authority right before the first remote command: the
/// grant must still be on the live binding at this generation, and the turn
/// must not have been cancelled.
fn authorize_device_action(
    binding: &RoomTurnBinding,
    capability: &str,
) -> Result<(), DeviceRefusal> {
    if binding.cancel.is_cancelled() {
        return Err(DeviceRefusal::authority_changed());
    }
    if granted_device_capabilities(binding)
        .iter()
        .any(|c| c == capability)
    {
        Ok(())
    } else {
        Err(DeviceRefusal::not_granted(capability))
    }
}

/// A device action that did not go ahead, with the code it is logged under.
struct DeviceRefusal {
    code: &'static str,
    message: String,
}

impl DeviceRefusal {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn not_granted(capability: &str) -> Self {
        Self::new(
            "not_granted",
            format!(
                "`{capability}` is not granted to this agent in this room; the room's owner must grant it on this agent's binding"
            ),
        )
    }

    fn authority_changed() -> Self {
        Self::new(
            "authority_changed",
            "this turn is no longer current; nothing was done to the device",
        )
    }
}

/// The audit line every device attempt leaves in room history (a System row,
/// rendered by its fixed rule) and in the append-only device action log.
#[derive(Clone)]
struct DeviceActionRecord<'a> {
    room: &'a str,
    agent: &'a str,
    admission_id: &'a str,
    generation: u64,
    capability: &'a str,
    reason: &'a str,
    before: &'a str,
    after: &'a str,
    outcome: &'a str,
    code: &'a str,
    /// Free text that may hold remote stderr. It goes to the append-only
    /// device action log only — never into durable room history
    /// (daemon contract: room failure logs carry fixed codes and
    /// correlation ids only).
    detail: &'a str,
}

impl DeviceActionRecord<'_> {
    /// The full record, for the append-only device action log.
    fn body(&self) -> Value {
        let mut line = self.room_body();
        line["detail"] = json!(self.detail);
        line
    }

    /// The room-history row: fixed identifiers and codes only. No reason text,
    /// no detail, no before/after free text beyond the state word.
    fn room_body(&self) -> Value {
        json!({
            "type": "room.device.action",
            "room_id": self.room,
            "agent_member_id": self.agent,
            "admission_id": self.admission_id,
            "generation": self.generation.to_string(),
            "capability": self.capability,
            "outcome": self.outcome,
            "reason_code": self.code,
        })
    }
}

/// Write one attempt to the append-only device action log and to room history.
/// The room line is threaded under the run's root so it sits with the ask, and
/// carries only fixed codes plus correlation ids: anything a device said stays
/// in the device action log.
fn log_device_action(binding: &RoomTurnBinding, record: &DeviceActionRecord<'_>) {
    // The append-only log first: it must hold every attempt, allowed or
    // refused, even when the room write fails. It is the one place the full
    // record (reason, before/after, device detail) is kept.
    let mut line = record.body();
    line["at"] = json!(chrono::Utc::now().to_rfc3339());
    line["requested_by"] = json!(binding.admission.operator_principal_id);
    if let Err(error) = append_jsonl(&device_action_log_path(), &line) {
        tracing::warn!(
            room = %binding.admission.room,
            capability = record.capability,
            %error,
            "device action log append failed"
        );
    }
    let room_body = record.room_body().to_string();
    let message = with_rooms(&binding.state, |store| {
        store
            .append_message_threaded(
                &binding.admission.room,
                "system",
                RoomParticipantKind::System,
                ocean_core::RoomMessageKind::System,
                &room_body,
                chrono::Utc::now(),
                (binding.thread_root > 0).then_some(binding.thread_root),
                None,
            )
            .or_else(|_| {
                // A stale thread root must not lose the line: post it top-level.
                store.append_message(
                    &binding.admission.room,
                    "system",
                    RoomParticipantKind::System,
                    ocean_core::RoomMessageKind::System,
                    &room_body,
                    chrono::Utc::now(),
                )
            })
    });
    match message {
        Ok(message) => publish_room_wake(&binding.state, &binding.admission.room, &message),
        Err(_) => tracing::warn!(
            room = %binding.admission.room,
            capability = record.capability,
            "device action room line could not be written"
        ),
    }
}

// ---- studio_comfyui_restart -----------------------------------------------

struct StudioComfyuiRestartTool {
    binding: RoomTurnBinding,
}

#[async_trait]
impl AgentTool for StudioComfyuiRestartTool {
    fn name(&self) -> &str {
        COMFYUI_RESTART_CAPABILITY
    }

    fn requires_permission(&self) -> bool {
        true
    }

    fn execute_timeout(&self, _args: &Value) -> Duration {
        // queue probe + restart + up to 90 s of readiness polling, with room.
        DEVICE_SSH_TIMEOUT * 2 + COMFYUI_READY_TIMEOUT + Duration::from_secs(30)
    }

    fn description(&self) -> &str {
        "Restart ComfyUI on the Mac Studio (its LaunchAgent), then wait until \
         it answers again. Use it when ComfyUI is down or its queue is stuck. \
         Refused while a render is running unless `force` is true — only force \
         a stuck job you have named in the reason. Reason required; capped per \
         day with a cooldown; every attempt is logged."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "reason": {
                    "type": "string",
                    "description": "What is wrong and why a restart is the fix."
                },
                "force": {
                    "type": "boolean",
                    "description": "True to restart even while a render is running.",
                    "default": false
                }
            },
            "required": ["reason"]
        })
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        let capability = COMFYUI_RESTART_CAPABILITY;
        let reason = match device_reason(&args) {
            Ok(reason) => reason,
            Err(error) => {
                self.binding
                    .log_refusal(capability, "reason_required", "", &error);
                return Err(error);
            }
        };
        match self.run(&reason, force_flag(&args)).await {
            Ok(result) => Ok(AgentToolResult::text(result)),
            Err(refusal) => Err(refusal.message),
        }
    }
}

impl StudioComfyuiRestartTool {
    async fn run(&self, reason: &str, force: bool) -> Result<String, DeviceRefusal> {
        let capability = COMFYUI_RESTART_CAPABILITY;
        let before = "unknown".to_string();
        // Guards first, each logged as its own refusal, so the log says why.
        if let Err(refusal) = authorize_device_action(&self.binding, capability) {
            self.binding
                .log_refusal(capability, refusal.code, &before, &refusal.message);
            return Err(refusal);
        }
        match check_device_budget(&self.binding, capability) {
            DeviceBudget::Ok => {}
            DeviceBudget::OverCap => {
                let refusal = self.refuse_over_cap(capability, &before);
                return Err(refusal);
            }
            DeviceBudget::CoolingDown { secs } => {
                return Err(self.refuse_cooldown(capability, &before, secs));
            }
        }
        // The pre-check: is a render running? Read before anything changes.
        // An unreachable Studio is refused either way: a restart cannot fix
        // the machine, and the budget is left unspent. A Studio that answers
        // while ComfyUI's API does not is the recovery case: refused without
        // `force`, since a render may be mid-flight unobserved, and allowed
        // with it.
        let check = match comfyui_running().await {
            Ok(running) => {
                if running {
                    QueueCheck::Running
                } else {
                    QueueCheck::Idle
                }
            }
            Err(DeviceRunError::Remote(_)) => QueueCheck::ApiDown,
            Err(error) => {
                let refusal = DeviceRefusal::new(
                    "device_unreachable",
                    format!("could not reach the Studio to read ComfyUI's queue: {error}; nothing was restarted"),
                );
                self.binding
                    .log_refusal(capability, refusal.code, &before, &refusal.message);
                return Err(refusal);
            }
        };
        if let QueueCheck::Running | QueueCheck::ApiDown = check {
            if !force {
                let refusal = match check {
                    QueueCheck::ApiDown => DeviceRefusal::new(
                        "queue_unavailable",
                        "ComfyUI's queue could not be read on the Studio (its API is not answering); nothing was restarted. Pass force=true with what is wrong named in the reason to restart it anyway.",
                    ),
                    _ => DeviceRefusal::new(
                        "render_running",
                        "ComfyUI is rendering right now; nothing was restarted. Pass force=true with the stuck job named in the reason if it must be interrupted.",
                    ),
                };
                self.binding
                    .log_refusal(capability, refusal.code, &before, &refusal.message);
                return Err(refusal);
            }
        }
        // Allowed. Charge the budget, then run the fixed commands.
        record_device_action(&self.binding, capability);
        let outcome = match ssh_to(STUDIO_HOST, COMFYUI_RESTART_COMMAND, None).await {
            Ok(_) => match wait_for_comfyui().await {
                Ok(true) => RestartOutcome::Ready,
                Ok(false) => RestartOutcome::NotReady,
                Err(error) => RestartOutcome::Failed(error.to_string()),
            },
            Err(error) => RestartOutcome::Failed(error.to_string()),
        };
        let queue_before = match check {
            QueueCheck::Running => "rendering",
            QueueCheck::Idle => "idle",
            QueueCheck::ApiDown => "unavailable",
        };
        let (after, result) = match &outcome {
            RestartOutcome::Ready => ("answering".to_string(), format!("ComfyUI restarted and answering on the Studio ({reason}).")),
            RestartOutcome::NotReady => ("not answering".to_string(), format!("ComfyUI was restarted but did not answer within {} s; check it on the Studio ({reason}).", COMFYUI_READY_TIMEOUT.as_secs())),
            RestartOutcome::Failed(error) => ("restart failed".to_string(), format!("ComfyUI restart failed: {error} ({reason}).")),
        };
        let code = match &outcome {
            RestartOutcome::Ready => "restarted",
            RestartOutcome::NotReady => "restarted_not_ready",
            RestartOutcome::Failed(_) => "restart_failed",
        };
        self.binding.log_allowed(
            capability,
            reason,
            &before,
            &after,
            code,
            &format!(
                "queue_before={queue_before} forced={force}{}",
                match &outcome {
                    RestartOutcome::Failed(error) => format!(" error={error}"),
                    _ => String::new(),
                }
            ),
        );
        Ok(result)
    }

    fn refuse_over_cap(&self, capability: &str, before: &str) -> DeviceRefusal {
        let refusal = DeviceRefusal::new(
            "daily_cap",
            format!(
                "`{capability}` limit reached ({DEVICE_DAILY_CAP} per day for this agent); a human must take this one"
            ),
        );
        self.binding
            .log_refusal(capability, refusal.code, before, &refusal.message);
        refusal
    }

    fn refuse_cooldown(&self, capability: &str, before: &str, secs: u64) -> DeviceRefusal {
        let refusal = DeviceRefusal::new(
            "cooldown",
            format!(
                "`{capability}` was used {} s ago; wait about {} minute(s) before trying again",
                DEVICE_COOLDOWN.as_secs().saturating_sub(secs),
                secs.div_ceil(60)
            ),
        );
        self.binding
            .log_refusal(capability, refusal.code, before, &refusal.message);
        refusal
    }
}

enum RestartOutcome {
    Ready,
    NotReady,
    Failed(String),
}

// ---- rail_kill_switch ------------------------------------------------------

struct RailKillSwitchTool {
    binding: RoomTurnBinding,
}

/// The stop state the model asked for: `on` writes the stop, `off` clears it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RailSwitch {
    On,
    Off,
}

impl RailSwitch {
    fn parse(args: &Value) -> Result<Self, DeviceRefusal> {
        match args.get("state").and_then(Value::as_str).map(str::trim) {
            Some("on") => Ok(Self::On),
            Some("off") => Ok(Self::Off),
            _ => Err(DeviceRefusal::new(
                "invalid_state",
                "`state` must be \"on\" (pause the rail) or \"off\" (resume posting)",
            )),
        }
    }
}

#[async_trait]
impl AgentTool for RailKillSwitchTool {
    fn name(&self) -> &str {
        RAIL_KILL_SWITCH_CAPABILITY
    }

    fn requires_permission(&self) -> bool {
        true
    }

    fn execute_timeout(&self, _args: &Value) -> Duration {
        DEVICE_SSH_TIMEOUT * 3 + Duration::from_secs(30)
    }

    fn description(&self) -> &str {
        "Turn the posting rail's kill switch on (pause all posting) or off \
         (resume). Use `on` when something is posting that must stop now. Use \
         `off` only when HQ set the stop; a stop someone else set is refused \
         and names who must clear it. Reason required; capped per day with a \
         cooldown; every flip is logged and written to the rail's ledger."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "state": {
                    "type": "string",
                    "enum": ["on", "off"],
                    "description": "\"on\" pauses the rail; \"off\" resumes it."
                },
                "reason": {
                    "type": "string",
                    "description": "Why the rail must stop, or why it may resume."
                }
            },
            "required": ["state", "reason"]
        })
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        let capability = RAIL_KILL_SWITCH_CAPABILITY;
        let reason = match device_reason(&args) {
            Ok(reason) => reason,
            Err(error) => {
                self.binding
                    .log_refusal(capability, "reason_required", "", &error);
                return Err(error);
            }
        };
        let state = match RailSwitch::parse(&args) {
            Ok(state) => state,
            Err(refusal) => {
                self.binding
                    .log_refusal(capability, refusal.code, "", &refusal.message);
                return Err(refusal.message);
            }
        };
        match self.run(&reason, state).await {
            Ok(result) => Ok(AgentToolResult::text(result)),
            Err(refusal) => Err(refusal.message),
        }
    }
}

impl RailKillSwitchTool {
    async fn run(&self, reason: &str, state: RailSwitch) -> Result<String, DeviceRefusal> {
        let capability = RAIL_KILL_SWITCH_CAPABILITY;
        if let Err(refusal) = authorize_device_action(&self.binding, capability) {
            self.binding
                .log_refusal(capability, refusal.code, "", &refusal.message);
            return Err(refusal);
        }
        match check_device_budget(&self.binding, capability) {
            DeviceBudget::Ok => {}
            DeviceBudget::OverCap => {
                let refusal = DeviceRefusal::new(
                    "daily_cap",
                    format!(
                        "`{capability}` limit reached ({DEVICE_DAILY_CAP} per day for this agent); a human must take this one"
                    ),
                );
                self.binding
                    .log_refusal(capability, refusal.code, "", &refusal.message);
                return Err(refusal);
            }
            DeviceBudget::CoolingDown { secs } => {
                let refusal = DeviceRefusal::new(
                    "cooldown",
                    format!(
                        "`{capability}` was used recently; wait about {} minute(s) before trying again",
                        secs.div_ceil(60)
                    ),
                );
                self.binding
                    .log_refusal(capability, refusal.code, "", &refusal.message);
                return Err(refusal);
            }
        }
        // The before state decides whether the flip is even allowed.
        let before = rail_pause_state().await.map_err(|error| {
            let refusal = DeviceRefusal::new(
                "device_unreachable",
                format!("could not read the rail's stop file: {error}; nothing was changed"),
            );
            self.binding
                .log_refusal(capability, refusal.code, "", &refusal.message);
            refusal
        })?;
        let before_text = pause_text(&before);
        match (state, &before) {
            // Off is refused unless HQ wrote the stop.
            (RailSwitch::Off, pause @ RailPauseState::Present { first_line })
                if !pause.is_hqs() =>
            {
                let refusal = DeviceRefusal::new(
                    "not_hq_pause",
                    format!(
                        "the rail's stop was not set by HQ (it reads: {first_line}); only {} may clear it. Nothing was changed.",
                        pause.who_must_clear()
                    ),
                );
                self.binding
                    .log_refusal(capability, refusal.code, &before_text, &refusal.message);
                return Err(refusal);
            }
            // Nothing to do: already in the asked-for state.
            (RailSwitch::Off, RailPauseState::Absent) => {
                let refusal = DeviceRefusal::new(
                    "already_off",
                    "the rail's stop is already off; nothing was changed",
                );
                self.binding
                    .log_refusal(capability, refusal.code, &before_text, &refusal.message);
                return Err(refusal);
            }
            (RailSwitch::On, RailPauseState::Present { first_line }) => {
                let refusal = DeviceRefusal::new(
                    "already_on",
                    format!("the rail's stop is already on (it reads: {first_line}); nothing was changed"),
                );
                self.binding
                    .log_refusal(capability, refusal.code, &before_text, &refusal.message);
                return Err(refusal);
            }
            _ => {}
        }
        // Allowed. Charge the budget, then run the one fixed write.
        record_device_action(&self.binding, capability);
        let seq = self.binding.thread_root;
        let outcome = match state {
            RailSwitch::On => {
                let body = hq_pause_body(reason, self.binding.admission.room.as_str(), seq);
                // `tee` reads the body from stdin; no byte of it is parsed.
                match ssh_to(
                    RAIL_HOST,
                    &format!(
                        "mkdir -p {d} && cat > {p}",
                        d = parent_of(RAIL_PAUSE_PATH),
                        p = RAIL_PAUSE_PATH
                    ),
                    Some(&body),
                )
                .await
                {
                    Ok(_) => SwitchOutcome::Flipped,
                    Err(error) => SwitchOutcome::Failed(error.to_string()),
                }
            }
            RailSwitch::Off => match ssh_to(
                RAIL_HOST,
                &format!(
                    "cd {d} && rm -f -- {f}",
                    d = parent_of(RAIL_PAUSE_PATH),
                    f = file_name_of(RAIL_PAUSE_PATH),
                ),
                None,
            )
            .await
            {
                Ok(_) => SwitchOutcome::Flipped,
                Err(error) => SwitchOutcome::Failed(error.to_string()),
            },
        };
        // Read the state back, the way the issue asks.
        let after = rail_pause_state().await.unwrap_or(RailPauseState::Present {
            first_line: "(unreadable)".to_string(),
        });
        let after_text = pause_text(&after);
        let matches = matches!(outcome, SwitchOutcome::Flipped)
            && matches!(
                (state, &after),
                (RailSwitch::On, RailPauseState::Present { .. })
                    | (RailSwitch::Off, RailPauseState::Absent)
            );
        let (code, result) = if matches {
            (
                if state == RailSwitch::On {
                    "paused"
                } else {
                    "resumed"
                },
                if state == RailSwitch::On {
                    format!("Rail stop ON — posting paused ({reason}). It will stay paused until HQ or a human turns it off.")
                } else {
                    format!("Rail stop OFF — posting resumes ({reason}).")
                },
            )
        } else if let SwitchOutcome::Failed(error) = &outcome {
            (
                "flip_failed",
                format!("Rail stop could not be turned {}: {error} ({reason}). The stop reads: {after_text}", if state == RailSwitch::On { "on" } else { "off" }),
            )
        } else {
            (
                "readback_mismatch",
                format!("Rail stop was written but reads back as {after_text}; check the rail ({reason})."),
            )
        };
        self.binding.log_allowed(
            capability,
            reason,
            &before_text,
            &after_text,
            code,
            &format!(
                "requested={}",
                if state == RailSwitch::On { "on" } else { "off" }
            ),
        );
        if matches {
            // The rail's ledger side-log, so rail reporting shows HQ's flip.
            let line = json!({
                "at": chrono::Utc::now().to_rfc3339(),
                "kind": "kill_switch",
                "state": if state == RailSwitch::On { "on" } else { "off" },
                "reason": reason,
                "by": format!("hq:{}/{}", self.binding.admission.room.as_str(), self.binding.admission.agent_member_id),
                "source": format!("{}#{}", self.binding.admission.room.as_str(), seq),
            });
            if let Err(error) = append_jsonl(&rail_side_log_path(), &line) {
                tracing::warn!(%error, "rail kill-switch side-log append failed");
            }
        }
        Ok(result)
    }
}

enum SwitchOutcome {
    Flipped,
    Failed(String),
}

fn pause_text(state: &RailPauseState) -> String {
    match state {
        RailPauseState::Absent => "off".to_string(),
        RailPauseState::Present { first_line } => format!("on: {first_line}"),
    }
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or(path)
}

fn file_name_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(_, name)| name).unwrap_or(path)
}

/// The room-turn methods shared by the two device tools.
impl RoomTurnBinding {
    fn log_refusal(&self, capability: &str, code: &'static str, before: &str, message: &str) {
        log_device_action(
            self,
            &DeviceActionRecord {
                room: self.admission.room.as_str(),
                agent: &self.admission.agent_member_id,
                admission_id: &self.admission.admission_id,
                generation: self.admission.generation,
                capability,
                reason: "",
                before,
                after: before,
                outcome: "refused",
                code,
                detail: message,
            },
        );
    }

    fn log_allowed(
        &self,
        capability: &str,
        reason: &str,
        before: &str,
        after: &str,
        code: &'static str,
        detail: &str,
    ) {
        log_device_action(
            self,
            &DeviceActionRecord {
                room: self.admission.room.as_str(),
                agent: &self.admission.agent_member_id,
                admission_id: &self.admission.admission_id,
                generation: self.admission.generation,
                capability,
                reason,
                before,
                after,
                outcome: "allowed",
                code,
                detail,
            },
        );
    }
}

struct RoomPostUpdateTool {
    binding: RoomTurnBinding,
    posted: AtomicU32,
}

#[async_trait]
impl AgentTool for RoomPostUpdateTool {
    fn name(&self) -> &str {
        "room_post_update"
    }

    fn description(&self) -> &str {
        "Post a short progress update to the room thread you were called from. \
         Use it at real milestones of long work (found the cause, tests pass, \
         opened a PR) — not for every step. Your final answer is posted \
         automatically; do not repeat it here."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "description": "One or two sentences of markdown."
                }
            },
            "required": ["text"]
        })
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        let text = post_text(&args, "text")?;
        if self.posted.fetch_add(1, Ordering::SeqCst) >= MAX_UPDATES_PER_RUN {
            return Err(format!(
                "update limit reached ({MAX_UPDATES_PER_RUN} per turn); continue the work"
            ));
        }
        self.binding.post(&text)?;
        self.binding.with_tracker(|t| t.posted_update(&text));
        Ok(AgentToolResult::text("posted"))
    }
}

struct RoomAskTool {
    binding: RoomTurnBinding,
}

#[async_trait]
impl AgentTool for RoomAskTool {
    fn name(&self) -> &str {
        "room_ask"
    }

    fn description(&self) -> &str {
        "Ask the room a clarifying question when you cannot proceed safely \
         without an answer. The question is posted in your thread and your turn \
         ends; you are called again with the room's reply. Ask one specific \
         question, only when guessing would be costly."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "question": {
                    "type": "string",
                    "description": "The question, in markdown."
                }
            },
            "required": ["question"]
        })
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        let question = post_text(&args, "question")?;
        let seq = self.binding.post(&question)?;
        self.binding
            .with_tracker(|t| t.awaiting_reply(&question, Some(seq)))
            .map_err(|_| "question posted, but could not park the room run".to_string())?;
        Ok(AgentToolResult {
            terminate: true,
            ..AgentToolResult::text(
                "Question posted. Your turn ends now; you will be called again with the reply.",
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_text_trims_and_bounds() {
        assert_eq!(
            post_text(&json!({"text": "  hi \n"}), "text").unwrap(),
            "hi"
        );
        assert!(post_text(&json!({"text": "   "}), "text").is_err());
        assert!(post_text(&json!({}), "text").is_err());
        assert!(post_text(&json!({"text": "x".repeat(MAX_POST_CHARS + 1)}), "text").is_err());
        assert!(post_text(&json!({"question": "why?"}), "question").is_ok());
    }
}
