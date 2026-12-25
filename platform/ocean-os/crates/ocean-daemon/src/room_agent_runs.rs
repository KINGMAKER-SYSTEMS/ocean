//! Room agent work cards (team-platform P3).
//!
//! Every room-convened agent turn gets one [`RoomAgentRun`]: a mutable
//! projection over that turn's own agent-session events, stored by
//! ocean-store and pushed to room SSE tails as `room_agent_run` frames. It is
//! never a second transcript — transcript rows stay append-only, and tool
//! steps/diffs stay in the agent session, which only the owner's surfaces read.
//!
//! Runs are local to the owning daemon and never cross federation.
//!
//! P4 adds the agent's voice inside the run: `room_post_update` progress posts,
//! `room_ask` parking (`AwaitingReply`, resumed by a human thread reply), and
//! in-room approvals (`AwaitingPermission`). The run has a decision token of its
//! own that only the owner's `POST .../runs/{run_id}/permission` route presents;
//! a connected device answers the same waiter without it.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use chrono::Utc;
use ocean_agent_sdk::AgentSessionId;
use ocean_core::{
    permission_details, PermissionStatus, RoomAgentRun, RoomAgentRunState, RoomKey,
    RoomRunPermission,
};
use ocean_runtime::AgentEvent;
use serde_json::Value;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::persistent_rooms::publish_room_access_wake;
use crate::{AppState, PermissionWaitHook};

/// Most recent runs a room tail or `GET .../runs` projects.
pub(crate) const ROOM_RUNS_LIMIT: usize = 50;
/// Longest summary kept on a run (characters).
const SUMMARY_CHARS: usize = 280;
/// Longest tool label kept on a run (characters).
const LABEL_CHARS: usize = 60;

/// Per-run permission decision tokens, held only in daemon memory for the
/// life of the turn. A room turn's permission waiters are bound to its token, so
/// on the owner's port the generic `/v1/permissions/{id}/decision` route cannot
/// resolve them; the room run route looks it up here. A connected device needs no
/// token, so for a device the generic route answers them too.
static RUN_DECISION_TOKENS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn tokens() -> std::sync::MutexGuard<'static, HashMap<String, String>> {
    RUN_DECISION_TOKENS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The live decision token for `run_id`, if its turn is still running.
pub(crate) fn run_decision_token(run_id: &str) -> Option<String> {
    tokens().get(run_id).cloned()
}

/// One thread answer's durable claim on a parked `room_ask` run.
///
/// The claim is taken before the successor is admitted and must always be
/// settled, even when the posting request's future is dropped mid-way (a
/// client disconnect cancels the handler at its next await). Settling
/// explicitly with [`AnswerClaim::settle`] reports the admission outcome; a
/// claim dropped unsettled settles from durable evidence instead, exactly as
/// restart recovery does: a successor run triggered by this answer closes the
/// run `Done`, otherwise the claim is released and the run stays parked, so
/// the next reply can claim it.
pub(crate) struct AnswerClaim {
    state: AppState,
    run: RoomAgentRun,
    answer_seq: u64,
    settled: bool,
}

impl AnswerClaim {
    /// Atomically claim `run` for the thread answer at `answer_seq`. `None`
    /// when the run is no longer parked or another answer already holds it,
    /// so of concurrent replies exactly one resumes the run.
    pub(crate) fn take(state: &AppState, run: &RoomAgentRun, answer_seq: u64) -> Option<Self> {
        match state
            .rooms
            .write(|store| store.claim_parked_room_agent_run(&run.run_id, answer_seq, Utc::now()))
        {
            Ok(Some(_)) => Some(Self {
                state: state.clone(),
                run: run.clone(),
                answer_seq,
                settled: false,
            }),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(room = %run.room_id, %e, "room agent run claim failed");
                None
            }
        }
    }

    /// Settle the claim. `resumed` (the successor turn was admitted) closes
    /// the run `Done`; otherwise the claim is released and the run stays
    /// parked with the answer still in its thread.
    pub(crate) fn settle(mut self, resumed: bool) {
        self.settled = true;
        let (run_id, answer_seq) = (self.run.run_id.clone(), self.answer_seq);
        self.finish(|store| {
            store.settle_room_agent_run_answer(&run_id, answer_seq, resumed, Utc::now())
        });
    }

    fn finish(
        &self,
        settle: impl FnOnce(
            &mut ocean_store::RoomWriter,
        ) -> Result<Option<RoomAgentRun>, ocean_store::RoomStoreError>,
    ) {
        match self.state.rooms.write(settle) {
            Ok(Some(_)) => publish_room_access_wake(&self.state, &self.run.room_id),
            Ok(None) => {}
            Err(e) => tracing::warn!(room = %self.run.room_id, %e, "room agent run settle failed"),
        }
    }
}

impl Drop for AnswerClaim {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let (run_id, answer_seq) = (self.run.run_id.clone(), self.answer_seq);
        self.finish(|store| {
            store.settle_room_agent_run_answer_from_evidence(&run_id, answer_seq, Utc::now())
        });
    }
}

/// Owns one run's projection and persists every change.
pub(crate) struct RunTracker {
    state: AppState,
    run: RoomAgentRun,
    cwd: String,
}

impl RunTracker {
    /// Create the run in `Queued` and publish it. `request_id` is the
    /// registered daemon request that executes this turn — the id the invoke
    /// response returns and `POST /v1/requests/{id}/cancel` accepts — so a
    /// client can tie the card to the request it may cancel.
    ///
    /// `trigger_seq` and `thread_root_seq` are `None` for a scheduled-tick
    /// wake (#502): nobody convened the agent and there is no thread. The wire
    /// fields stay non-optional `u64` (the Surface decoders and the frozen
    /// wire fixture read them), so `None` is recorded as `0`, a value no
    /// transcript row can carry because room seqs start at 1.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        state: AppState,
        room: RoomKey,
        agent_id: &str,
        session_id: AgentSessionId,
        request_id: Uuid,
        trigger_seq: Option<u64>,
        thread_root_seq: Option<u64>,
        cwd: String,
    ) -> Result<Self, ocean_store::RoomStoreError> {
        let now = Utc::now();
        let mut tracker = Self {
            state,
            run: RoomAgentRun {
                run_id: Uuid::new_v4().to_string(),
                room_id: room,
                agent_id: agent_id.to_string(),
                session_id: session_id.to_string(),
                trigger_seq: trigger_seq.unwrap_or(0),
                thread_root_seq: thread_root_seq.unwrap_or(0),
                state: RoomAgentRunState::Queued,
                started_at: now,
                updated_at: now,
                summary: None,
                files_changed: Vec::new(),
                tool_count: 0,
                reply_seq: None,
                pending_permission: None,
                answer_seq: None,
                request_id: Some(request_id.to_string()),
            },
            cwd,
        };
        tracker.try_save()?;
        Ok(tracker)
    }

    pub(crate) fn run_id(&self) -> &str {
        &self.run.run_id
    }

    pub(crate) fn is_parked(&self) -> bool {
        self.run.state.is_parked()
    }

    /// Mint and register this run's permission decision token.
    pub(crate) fn mint_decision_token(&self) -> String {
        let token = Uuid::new_v4().simple().to_string();
        tokens().insert(self.run.run_id.clone(), token.clone());
        token
    }

    /// The turn is blocked on `request`.
    pub(crate) fn awaiting_permission(&mut self, request: &PermissionStatus) {
        if self.run.state.is_terminal() {
            return;
        }
        self.run.pending_permission = Some(RoomRunPermission {
            permission_id: request.permission_id.to_string(),
            tool: request.tool.clone(),
            tool_label: tool_label(&request.tool, &request.args, &self.cwd),
            person_required: request.person_required,
            details: if request.person_required {
                permission_details(&request.args)
            } else {
                Vec::new()
            },
        });
        self.run.state = RoomAgentRunState::AwaitingPermission;
        self.save();
    }

    /// The pending permission was decided (or cancelled).
    pub(crate) fn permission_resolved(&mut self) {
        if self.run.pending_permission.take().is_none() {
            return;
        }
        if !self.run.state.is_terminal() {
            self.run.state = RoomAgentRunState::Thinking;
        }
        self.save();
    }

    /// `room_post_update`: the agent's latest progress line becomes the
    /// card summary.
    pub(crate) fn posted_update(&mut self, text: &str) {
        if self.run.state.is_terminal() {
            return;
        }
        self.run.summary = summarize(text);
        self.save();
    }

    /// `room_ask`: park the run until a human answers in its thread.
    pub(crate) fn awaiting_reply(
        &mut self,
        question: &str,
        ask_seq: Option<u64>,
    ) -> Result<(), ocean_store::RoomStoreError> {
        if self.run.state.is_terminal() {
            return Err(ocean_store::RoomStoreError::Encode(
                "room_agent_run_closed".into(),
            ));
        }
        let previous = self.run.clone();
        self.run.summary = summarize(question);
        self.run.reply_seq = ask_seq;
        self.run.state = RoomAgentRunState::AwaitingReply;
        if let Err(error) = self.try_save() {
            // The turn must not treat a failed write as a parked run, nor may
            // a later progress save silently retry this unacknowledged park.
            self.run = previous;
            return Err(error);
        }
        if !self.is_parked() {
            return Err(ocean_store::RoomStoreError::Encode(
                "room_agent_run_closed".into(),
            ));
        }
        Ok(())
    }

    /// Best-effort progress projection. Admission and parking must instead
    /// propagate `try_save` errors because their success promises durability.
    fn save(&mut self) {
        if let Err(e) = self.try_save() {
            tracing::warn!(room = %self.run.room_id, %e, "room agent run write failed");
        }
    }

    /// Persist this turn's projection without regressing another writer's
    /// terminal state or answer claim. Publish only a committed write.
    fn try_save(&mut self) -> Result<(), ocean_store::RoomStoreError> {
        let mut run = self.run.clone();
        run.updated_at = Utc::now();
        let (stored, landed) = self
            .state
            .rooms
            .write(|store| store.put_room_agent_run_from_turn(&run))?;
        self.run = stored;
        if landed {
            publish_room_access_wake(&self.state, &run.room_id);
        }
        Ok(())
    }

    /// Move to `next` unless the run is already terminal or unchanged.
    ///
    /// A pending permission keeps the card `AwaitingPermission`: the wait hook
    /// runs synchronously, but runtime events reach the watcher through two
    /// channels, so a delta queued before the wait can land after it and must
    /// not hide the approval the turn is blocked on.
    pub(crate) fn set_state(&mut self, next: RoomAgentRunState) {
        if self.run.state.is_terminal()
            || self.run.state.is_parked()
            || self.run.pending_permission.is_some()
            || self.run.state == next
        {
            return;
        }
        self.run.state = next;
        self.save();
    }

    /// Record a tool call: bump the count, label the running step, and note a
    /// written path.
    pub(crate) fn tool_started(&mut self, name: &str, args: &Value) {
        if self.run.state.is_terminal() || self.run.state.is_parked() {
            return;
        }
        self.run.tool_count = self.run.tool_count.saturating_add(1);
        if let Some(path) = written_path(name, args, &self.cwd) {
            if !self.run.files_changed.contains(&path) {
                self.run.files_changed.push(path);
            }
        }
        // A lagging start never replaces a pending approval (see `set_state`).
        if self.run.pending_permission.is_none() {
            self.run.state = RoomAgentRunState::RunningTool {
                label: tool_label(name, args, &self.cwd),
            };
        }
        self.save();
    }

    pub(crate) fn finish_done(&mut self, reply: &str, reply_seq: Option<u64>) {
        tokens().remove(&self.run.run_id);
        if self.run.state.is_terminal() || self.run.state.is_parked() {
            return;
        }
        self.run.pending_permission = None;
        self.run.summary = summarize(reply);
        self.run.reply_seq = reply_seq;
        self.run.state = RoomAgentRunState::Done;
        self.save();
    }

    /// The turn's request settled `Cancelled` (an owner cancel, including a
    /// late success the cancel won): the card ends `Cancelled`, not `Failed`.
    pub(crate) fn finish_cancelled(&mut self) {
        tokens().remove(&self.run.run_id);
        if self.run.state.is_terminal() {
            return;
        }
        self.run.pending_permission = None;
        self.run.state = RoomAgentRunState::Cancelled;
        self.save();
    }

    pub(crate) fn finish_failed(&mut self, reason: &str) {
        tokens().remove(&self.run.run_id);
        if self.run.state.is_terminal() {
            return;
        }
        self.run.pending_permission = None;
        self.run.state = RoomAgentRunState::Failed {
            reason: truncate(
                reason.lines().next().unwrap_or("turn failed"),
                SUMMARY_CHARS,
            ),
        };
        self.save();
    }
}

/// Fold this turn's own runtime events (its `PromptControl` event sink) into
/// the tracker. Room turns have no product SSE bridge, so the sink is the only
/// live source for the card. Ends when the turn drops its sender.
pub(crate) async fn watch_runtime_events(
    tracker: Arc<Mutex<RunTracker>>,
    mut events: mpsc::UnboundedReceiver<AgentEvent>,
) {
    while let Some(event) = events.recv().await {
        let mut tracker = match tracker.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        apply_runtime_event(&mut tracker, &event);
    }
}

/// Show each permission wait of the turn on its card until it is over.
pub(crate) fn permission_wait_hook(tracker: Arc<Mutex<RunTracker>>) -> PermissionWaitHook {
    let room = match tracker.lock() {
        Ok(guard) => guard.run.room_id.to_string(),
        Err(poisoned) => poisoned.into_inner().run.room_id.to_string(),
    };
    let tell = move |request: Option<&PermissionStatus>| {
        let mut tracker = match tracker.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        match request {
            Some(request) => tracker.awaiting_permission(request),
            None => tracker.permission_resolved(),
        }
    };
    PermissionWaitHook {
        room: Some(room),
        tell: Box::new(tell),
    }
}

fn apply_runtime_event(tracker: &mut RunTracker, event: &AgentEvent) {
    match event {
        AgentEvent::ToolExecutionStart {
            tool_name, args, ..
        } => tracker.tool_started(tool_name, args),
        AgentEvent::TurnStart { .. }
        | AgentEvent::TextDelta { .. }
        | AgentEvent::ThinkingDelta { .. }
        | AgentEvent::ToolExecutionEnd { .. } => {
            tracker.set_state(RoomAgentRunState::Thinking);
        }
        _ => {}
    }
}

/// A short, human label for a running tool step.
pub(crate) fn tool_label(name: &str, args: &Value, cwd: &str) -> String {
    let detail = if let Some(path) = arg_path(args) {
        Some(relative(path, cwd))
    } else {
        ["command", "cmd", "pattern", "query", "url"]
            .iter()
            .find_map(|key| args.get(*key).and_then(Value::as_str))
            .map(|s| s.lines().next().unwrap_or("").trim().to_string())
    };
    let label = match detail.filter(|d| !d.is_empty()) {
        Some(d) => format!("{name} {d}"),
        None => name.to_string(),
    };
    truncate(&label, LABEL_CHARS)
}

/// The workspace-relative path a writing tool touches, if any.
pub(crate) fn written_path(name: &str, args: &Value, cwd: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let writes = ["edit", "write", "patch", "create", "apply"]
        .iter()
        .any(|verb| lower.contains(verb));
    if !writes {
        return None;
    }
    arg_path(args).map(|p| relative(p, cwd))
}

fn arg_path(args: &Value) -> Option<&str> {
    ["path", "file_path", "filePath", "file"]
        .iter()
        .find_map(|key| args.get(*key).and_then(Value::as_str))
        .filter(|p| !p.trim().is_empty())
}

fn relative(path: &str, cwd: &str) -> String {
    let cwd = cwd.trim_end_matches('/');
    match path.strip_prefix(cwd) {
        Some(rest) if !cwd.is_empty() && rest.starts_with('/') => rest[1..].to_string(),
        _ => path.to_string(),
    }
}

/// First paragraph of a reply, bounded.
pub(crate) fn summarize(reply: &str) -> Option<String> {
    let first = reply.split("\n\n").map(str::trim).find(|p| !p.is_empty())?;
    Some(truncate(first, SUMMARY_CHARS))
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{fake_convene_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
    use ocean_store::RoomStore as _;
    use serde_json::json;

    #[test]
    fn tool_label_prefers_relative_path_then_command() {
        assert_eq!(
            tool_label("edit", &json!({"path": "/repo/src/lib.rs"}), "/repo"),
            "edit src/lib.rs"
        );
        assert_eq!(
            tool_label("bash", &json!({"command": "cargo test\n--x"}), "/repo"),
            "bash cargo test"
        );
        assert_eq!(tool_label("todo", &json!({}), "/repo"), "todo");
        assert!(
            tool_label("bash", &json!({"command": "x".repeat(200)}), "/")
                .chars()
                .count()
                <= 60
        );
    }

    #[test]
    fn written_path_only_for_writing_tools() {
        assert_eq!(
            written_path(
                "hashline_edit",
                &json!({"file_path": "/repo/a.rs"}),
                "/repo"
            ),
            Some("a.rs".into())
        );
        assert_eq!(
            written_path("read", &json!({"path": "/repo/a.rs"}), "/repo"),
            None
        );
        assert_eq!(
            written_path("write", &json!({"path": "/elsewhere/b.rs"}), "/repo"),
            Some("/elsewhere/b.rs".into())
        );
        assert_eq!(written_path("write", &json!({}), "/repo"), None);
    }

    #[test]
    fn arg_path_reads_each_known_key_alone() {
        assert_eq!(arg_path(&json!({"path": "a.rs"})), Some("a.rs"));
        assert_eq!(arg_path(&json!({"file_path": "b.rs"})), Some("b.rs"));
        assert_eq!(arg_path(&json!({"filePath": "c.rs"})), Some("c.rs"));
        assert_eq!(arg_path(&json!({"file": "d.rs"})), Some("d.rs"));
    }

    #[test]
    fn arg_path_prefers_path_over_other_keys() {
        let args = json!({"file": "d.rs", "filePath": "c.rs", "file_path": "b.rs", "path": "a.rs"});
        assert_eq!(arg_path(&args), Some("a.rs"));
        let args = json!({"file": "d.rs", "filePath": "c.rs", "file_path": "b.rs"});
        assert_eq!(arg_path(&args), Some("b.rs"));
    }

    #[test]
    fn arg_path_skips_non_string_values_for_later_keys() {
        assert_eq!(
            arg_path(&json!({"path": 42, "file_path": "b.rs"})),
            Some("b.rs")
        );
        assert_eq!(
            arg_path(&json!({"path": null, "file": "d.rs"})),
            Some("d.rs")
        );
    }

    #[test]
    fn arg_path_blank_first_string_yields_none() {
        // The blank filter applies to the first string found, not to the
        // next candidate key, so a whitespace-only "path" hides "file_path".
        assert_eq!(arg_path(&json!({"path": "   "})), None);
        assert_eq!(
            arg_path(&json!({"path": " \t ", "file_path": "b.rs"})),
            None
        );
    }

    #[test]
    fn arg_path_empty_object_is_none() {
        assert_eq!(arg_path(&json!({})), None);
    }

    #[test]
    fn summarize_takes_first_paragraph() {
        assert_eq!(
            summarize("\n\nFixed the bug.\nDetails.\n\nMore."),
            Some("Fixed the bug.\nDetails.".into())
        );
        assert_eq!(summarize("   "), None);
        assert!(summarize(&"y".repeat(400)).unwrap().chars().count() <= 280);
    }

    fn start_tracker(tmp: &tempfile::TempDir) -> (AppState, RunTracker) {
        let state = fake_convene_state(tmp);
        let key = RoomKey::new("set-state-room");
        state.rooms.write(|store| {
            store
                .create(key.clone(), "Set State", None, Utc::now())
                .expect("room fixture");
        });
        let tracker = RunTracker::start(
            state.clone(),
            key,
            "agent",
            AgentSessionId::new_v4(),
            Uuid::new_v4(),
            Some(1),
            Some(1),
            String::new(),
        )
        .expect("durable run");
        (state, tracker)
    }

    fn stored_state(state: &AppState, tracker: &RunTracker) -> RoomAgentRunState {
        state
            .rooms
            .read(|store| store.room_agent_run(tracker.run_id()))
            .unwrap()
            .expect("stored run")
            .state
    }

    #[tokio::test]
    async fn set_state_moves_a_running_run_and_persists_it() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
        let tmp = tempfile::tempdir().unwrap();
        let (state, mut tracker) = start_tracker(&tmp);
        assert_eq!(stored_state(&state, &tracker), RoomAgentRunState::Queued);

        tracker.set_state(RoomAgentRunState::Thinking);
        assert_eq!(tracker.run.state, RoomAgentRunState::Thinking);
        assert_eq!(stored_state(&state, &tracker), RoomAgentRunState::Thinking);

        // Moving to the state it is already in changes nothing.
        let updated_at = tracker.run.updated_at;
        tracker.set_state(RoomAgentRunState::Thinking);
        assert_eq!(tracker.run.updated_at, updated_at);
        assert_eq!(stored_state(&state, &tracker), RoomAgentRunState::Thinking);
    }

    fn request(person_required: bool) -> PermissionStatus {
        PermissionStatus {
            permission_id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            session_id: None,
            tool: "stop_job".into(),
            reason: "permission required for stop_job".into(),
            args: json!({"reason": "stuck", "ref": "job-7"}),
            created_at: Utc::now(),
            person_required,
            can_always_allow: false,
            room: None,
        }
    }

    /// A run is stored and sent to every room screen, so it holds arguments
    /// only while somebody has to see them, and never those of an ordinary call.
    #[tokio::test]
    async fn only_a_call_that_needs_a_person_puts_its_details_on_the_card() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
        let tmp = tempfile::tempdir().unwrap();
        let (state, mut tracker) = start_tracker(&tmp);
        let run_id = tracker.run_id().to_string();
        let stored = || {
            state
                .rooms
                .read(|store| store.room_agent_run(&run_id))
                .unwrap()
                .expect("stored run")
                .pending_permission
        };

        tracker.awaiting_permission(&request(false));
        let ordinary = stored().unwrap();
        assert!(!ordinary.person_required && ordinary.details.is_empty());

        tracker.awaiting_permission(&request(true));
        let marked = stored().unwrap();
        assert!(marked.person_required);
        assert_eq!(
            marked
                .details
                .iter()
                .flat_map(|detail| detail.lines())
                .collect::<Vec<_>>(),
            ["ref: job-7", "The agent says: stuck"]
        );

        tracker.permission_resolved();
        assert_eq!(stored(), None);
    }

    #[tokio::test]
    async fn set_state_keeps_awaiting_permission_while_a_permission_is_pending() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
        let tmp = tempfile::tempdir().unwrap();
        let (state, mut tracker) = start_tracker(&tmp);
        tracker.awaiting_permission(&request(false));

        // A delta queued before the wait lands late and must not hide the card.
        tracker.set_state(RoomAgentRunState::Thinking);
        tracker.set_state(RoomAgentRunState::RunningTool {
            label: "late".into(),
        });
        assert_eq!(tracker.run.state, RoomAgentRunState::AwaitingPermission);
        assert!(tracker.run.pending_permission.is_some());
        assert_eq!(
            stored_state(&state, &tracker),
            RoomAgentRunState::AwaitingPermission
        );
    }

    #[tokio::test]
    async fn set_state_is_ignored_once_the_run_is_terminal() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
        let tmp = tempfile::tempdir().unwrap();
        let (state, mut done) = start_tracker(&tmp);
        done.finish_done("all set", None);
        done.set_state(RoomAgentRunState::Thinking);
        assert_eq!(done.run.state, RoomAgentRunState::Done);
        assert_eq!(stored_state(&state, &done), RoomAgentRunState::Done);

        let (state, mut cancelled) = start_tracker(&tmp);
        cancelled.finish_cancelled();
        cancelled.set_state(RoomAgentRunState::Thinking);
        assert_eq!(cancelled.run.state, RoomAgentRunState::Cancelled);
        assert_eq!(
            stored_state(&state, &cancelled),
            RoomAgentRunState::Cancelled
        );
    }

    #[tokio::test]
    async fn set_state_is_ignored_while_the_run_is_parked() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
        let tmp = tempfile::tempdir().unwrap();
        let (state, mut tracker) = start_tracker(&tmp);
        tracker.awaiting_reply("Which colour?", None).unwrap();
        assert!(tracker.is_parked());

        tracker.set_state(RoomAgentRunState::Thinking);
        assert_eq!(tracker.run.state, RoomAgentRunState::AwaitingReply);
        assert_eq!(
            stored_state(&state, &tracker),
            RoomAgentRunState::AwaitingReply
        );
    }
}
