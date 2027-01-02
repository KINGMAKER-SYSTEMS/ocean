//! Messages: turns sent with an id of the caller's own (`message_id`), and work
//! that Ocean queues for a session itself.
//!
//! `POST /v1/agent/turns` answers a repeated id with the first answer instead
//! of starting the work twice. The id is the turn id, and one row per id in
//! `rooms.db` holds what a repeat needs:
//!
//! - The row is written under the session lease, just before the session file
//!   records the turn. No row, no turn.
//! - It gets its final state under the same lease. An outcome that cannot be
//!   saved stays in memory and is retried; `/health` counts these as
//!   `message_writes_pending`.
//! - A row that a dead daemon left `running` is compared with the session file
//!   before the next daemon accepts requests ([`after_restart`]). It takes over
//!   how the turn ended, the turn is resumed once if its caller asked for that
//!   or a person wrote it ([`goes_on`]), or it is `interrupted`.
//! - A cancel is saved before the turn is told, and only a saved one counts.
//!   Shutdown stops its last turns the same way, but leaves their rows
//!   `running` for the next daemon.
//! - The final state is saved together with the turn's result, so
//!   `GET /v1/messages/{id}` tells how a turn ended, also after a restart. It
//!   can wait for the turn to end or to need a permission. For callers a turn
//!   runs until its session is free, so they may send the next one at once. A
//!   provider's own words about a failure are shown while the request list has
//!   them and never saved.
//!
//! - Work for a session that may be busy is saved as `queued`
//!   ([`SessionMessages::enqueue`]). `message_dispatcher.rs` starts it.
//! - A message whose turn has ended waits while something that it sent is open
//!   (`helpers.rs`). `wakes.rs` goes on with it.
//! - A message whose turn no provider can serve now waits, and goes on when one can
//!   (`provider_wait.rs`). Both can hold for one message, and then this comes first.
//! - A stop reaches everything beneath a message. It is saved for all of them at
//!   once, and that ends those without a turn. The dispatcher tells the turns of
//!   the others. A deadline that has passed is such a stop. The end of a wait for a
//!   provider is none: what the message has sent goes on.
//!
//! A turn without `message_id` has no row unless it has to wait, but stopping it stops
//! what else its session has running or waiting. The design that this is a part of is in
//! `docs/SESSION_MESSAGES.md`.

mod provider_waits;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    mem,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, PoisonError, Weak,
    },
    time::Duration,
};

use anyhow::Context;
use axum::{
    body::{Body, Bytes},
    extract::{
        rejection::{JsonRejection, QueryRejection},
        FromRequest, Path as UrlPath, Query, Request, State,
    },
    http::StatusCode,
    Json,
};
use chrono::Utc;
use ocean_agent::AgentRuntime;
use ocean_agent_sdk::{
    AgentSessionId, AgentTurnId, AgentTurnRequest, AgentTurnResponse, AgentTurnStatus, OnRestart,
};
use ocean_core::{
    PendingContinuation, PermissionStatus, PromptRequest, PromptResponse, RequestId, SessionDetail,
    SessionId,
};
use ocean_runtime::reading;
use ocean_store::{
    DueMessages, Enqueued, RoomStoreError, SessionMessage, SessionMessageState,
    SessionMessageStore, StopMessages,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::{
    sync::{Notify, OwnedMutexGuard},
    time::Instant,
};
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;

use super::{
    devices::{DeviceCaller, DEVICE_CLIENT},
    helpers,
    jobs::{Jobs, Place},
    pending_permissions_snapshot,
    people::Proven,
    provider_wait::{self, Shown, Wait},
    questions,
    turn_continuation::continuation_prompt,
    turn_failure, AppState, PermissionWaitHook, RequestRegistry, TURN_ADMISSION_FAILED,
};

/// Reported by `/health` as `session_messages`, so a caller can tell whether
/// this daemon honours `message_id` (1), serves `/v1/messages` (2), honours
/// `on_restart` and `create_if_missing` (3), cancels messages with all beneath
/// them (4), resumes what a person wrote ([`goes_on`], 5), lets the turn of a person
/// wait for a provider (6) and lets a message ask its sender (7).
pub(crate) const VERSION: u32 = 7;

/// The id could not be saved, so nothing ran.
pub(crate) const NOT_SAVED: &str = "message_not_saved";
/// The id could not be looked up, so its turn may have run.
pub(crate) const LOOKUP_FAILED: &str = "message_lookup_failed";
const CONFLICT: &str = "message_id_conflict";
/// The label of a sender that names no client type.
const UNKNOWN_CLIENT: &str = "unknown";
pub(crate) const NOT_FOUND: &str = "message_not_found";
/// The message was stopped before its turn could start.
const ENDED: &str = "message_ended";
/// Why a message is not queued.
const RECEIVER_FULL: &str = "receiver_full";
const PARENT_ENDED: &str = "parent_ended";
const TOO_DEEP: &str = "too_deep";
const SENDER_FULL: &str = "sender_full";
const CHAIN_FULL: &str = "chain_full";
const ALREADY_ASKED: &str = "already_asked";

/// Reasons of a row's end that are not the turn's own.
const CANCELLED: &str = SessionMessage::CANCELLED;
/// The turn was cancelled, but nobody asked for it.
const BY_OCEAN: &str = "by_ocean";
/// A restart cut the turn off, and it does not run again.
const DAEMON_RESTARTED: &str = SessionMessage::DAEMON_RESTARTED;
/// Nothing tells how far the turn got, so it does not run again.
pub(crate) const UNKNOWN_OUTCOME: &str = "unknown_outcome";
/// Admission refused a queued message in words that have no code.
const NOT_ADMITTED: &str = "not_admitted";

/// The most bytes a result keeps of the turn's text. The session has all of it.
const RESULT_TEXT_LIMIT: usize = 32 * 1024;
const LONGEST_WAIT_SECS: u64 = 55;
const LONGEST_LIST: u32 = 200;
/// The most messages that wait for one session.
pub(crate) const MAX_QUEUED: u32 = 16;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const RESULT_DAYS: u32 = 7;
const ROW_DAYS: u32 = 90;

pub(crate) const FIRST_RETRY: Duration = Duration::from_secs(1);
pub(crate) const LAST_RETRY: Duration = Duration::from_secs(60);

/// The typed turn request plus, when it carries a `message_id`, the hash of
/// the JSON it came from. Rejects exactly what `Json<AgentTurnRequest>` does.
pub(crate) struct TurnSubmission {
    pub(crate) request: AgentTurnRequest,
    /// The connected device that sent it; none on this computer's own port.
    pub(crate) device: Option<DeviceCaller>,
    pub(crate) proven: Proven,
    body_hash: String,
}

impl TurnSubmission {
    fn new(request: AgentTurnRequest, body: impl FnOnce(&AgentTurnRequest) -> Vec<u8>) -> Self {
        let body_hash = match request.message_id {
            Some(_) => body_hash(&body(&request)),
            None => String::new(),
        };
        Self {
            request,
            device: None,
            proven: Proven::default(),
            body_hash,
        }
    }
}

impl From<AgentTurnRequest> for TurnSubmission {
    fn from(request: AgentTurnRequest) -> Self {
        Self::new(request, |request| {
            serde_json::to_vec(request).expect("turn request serializes")
        })
    }
}

impl FromRequest<AppState> for TurnSubmission {
    type Rejection = JsonRejection;

    async fn from_request(request: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        // Keep the chunks as the ordinary extractor reads them, so its checks,
        // their order and its size limit all stay its own.
        let chunks = Arc::new(Mutex::new(Vec::<Bytes>::new()));
        let seen = Arc::clone(&chunks);
        let (mut parts, body) = request.into_parts();
        let proven = Proven::of(&parts, state);
        let device = parts.extensions.remove::<DeviceCaller>();
        let body = Body::from_stream(body.into_data_stream().map(move |chunk| {
            if let Ok(bytes) = &chunk {
                lock(&seen).push(bytes.clone());
            }
            chunk
        }));
        let Json(request) = Json::from_request(Request::from_parts(parts, body), state).await?;
        let mut submission = Self::new(request, |_| lock(&chunks).concat());
        if device.is_some() {
            submission.request.client_type = Some(DEVICE_CLIENT.to_string());
        }
        submission.device = device;
        submission.proven = proven;
        Ok(submission)
    }
}

/// SHA-256 of the request without the fields that may differ between two
/// sendings of the same request, with sorted keys. A null field counts as
/// absent.
fn body_hash(body: &[u8]) -> String {
    fn canonical(value: Value) -> Value {
        match value {
            Value::Object(fields) => Value::Object(
                fields
                    .into_iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(key, value)| (key, canonical(value)))
                    .collect::<BTreeMap<_, _>>()
                    .into_iter()
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
            other => other,
        }
    }
    let canonical = serde_json::from_slice(body).map(|mut value: Value| {
        if let Some(fields) = value.as_object_mut() {
            for name in ["message_id", "decision_token", "client_context"] {
                fields.remove(name);
            }
        }
        canonical(value).to_string().into_bytes()
    });
    // Unreachable for a body the typed extractor took, bar a number in an
    // ignored field that is out of range.
    let bytes = canonical.unwrap_or_else(|_| body.to_vec());
    format!("{:x}", Sha256::digest(bytes))
}

/// How a row ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    Finished {
        state: SessionMessageState,
        reason: Option<String>,
        /// JSON for the row; `None` when only the session file knows the end.
        result: Option<String>,
        finished_ms: i64,
        /// Its turn ended so. The message itself waits if something beneath it is open.
        of_turn: bool,
    },
    /// The wake that went on with it came to nothing, so it waits again. Ocean `cut_off`
    /// one that had begun.
    PutBack { cut_off: bool },
    /// Admission refused before the turn existed: the row goes away.
    Refused,
}

impl Outcome {
    /// An end that the turn did not report itself.
    fn ended(state: SessionMessageState, reason: &str) -> Self {
        Self::Finished {
            state,
            reason: Some(reason.into()),
            result: None,
            finished_ms: Utc::now().timestamp_millis(),
            of_turn: false,
        }
    }

    pub(crate) fn interrupted(reason: &str) -> Self {
        Self::ended(SessionMessageState::Interrupted, reason)
    }

    fn of(turn: &PromptResponse) -> Self {
        let state = match (turn.ok, turn.stop_reason.as_str()) {
            (true, _) => SessionMessageState::Done,
            (false, CANCELLED) => SessionMessageState::Cancelled,
            (false, _) => SessionMessageState::Failed,
        };
        let reason = (!turn.ok).then_some(turn.stop_reason.as_str());
        Self::with_result(turn, state, reason, turn.saved_failure())
    }

    /// The end of a message with what its turn left. As in `/v1/requests`, only a
    /// failed one has an error.
    fn with_result(
        turn: &PromptResponse,
        state: SessionMessageState,
        reason: Option<&str>,
        error: Option<String>,
    ) -> Self {
        let error = error.filter(|_| state == SessionMessageState::Failed);
        Self::Finished {
            state,
            reason: reason.map(Into::into),
            result: Some(saved_result(turn, error)),
            finished_ms: Utc::now().timestamp_millis(),
            of_turn: true,
        }
    }

    /// The same, with the time at which a provider may answer again.
    fn free_again(mut self, at_ms: Option<i64>) -> Self {
        if let (
            Self::Finished {
                result: Some(result),
                ..
            },
            Some(at_ms),
        ) = (&mut self, at_ms)
        {
            let mut told: Value = serde_json::from_str(result).unwrap_or_default();
            told["free_again_ms"] = json!(at_ms);
            *result = told.to_string();
        }
        self
    }

    /// The same for a message that has had a turn: it waits for what that has sent.
    pub(crate) fn after_a_turn(mut self) -> Self {
        if let Self::Finished { of_turn, .. } = &mut self {
            *of_turn = true;
        }
        self
    }

    /// Admission will never start this message. Its refusals begin with a code,
    /// or are a sentence.
    pub(crate) fn not_admitted(refusal: &str) -> Self {
        let code = refusal.split(':').next().unwrap_or_default();
        let is_code = !code.is_empty() && code.chars().all(|c| c == '_' || c.is_ascii_lowercase());
        let reason = if is_code { code } else { NOT_ADMITTED };
        let turn = turn_failure(RequestId::nil(), SessionId::nil(), reason);
        let state = SessionMessageState::Failed;
        let mut outcome = Self::with_result(&turn, state, Some(reason), Some(refusal.into()));
        if let Self::Finished { of_turn, .. } = &mut outcome {
            *of_turn = false;
        }
        outcome
    }
}

/// What the shell of a helper is called in a saved list. An Ocean that does not know
/// `helper` knows no such tool either, and gives the session no shell instead of a free one.
pub(crate) const READING_SHELL: &str = "bash:reads";

/// What a row keeps so that its turn can start later, or once more after a restart.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct SavedRequest {
    /// The [`config_dir`] of the daemon that got the request. A daemon started on
    /// a copy of the database has another one and must not run the turn, which
    /// may still be running where the copy came from.
    pub(crate) config_dir: String,
    /// The connected device that sent it. The turn is the device's work, also
    /// after a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) device: Option<String>,
    /// All that its turns may ever use, whatever the agent lists by then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tools: Option<Vec<String>>,
    /// The session that works on it is a helper of the one that sent it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) helper: bool,
    /// What the task is, in its own first words. The sender may no longer have in its
    /// history that it sent it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) about: Option<String>,
    /// The chat that sent it stays on its owner's own computers, and so does this work.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) local_only: bool,
    /// Set while it waits for a provider and in the turn after that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) wait: Option<Wait>,
    pub(crate) request: AgentTurnRequest,
}

impl SavedRequest {
    /// The request of a turn that no other session sent.
    pub(crate) fn new(
        request: AgentTurnRequest,
        device: Option<String>,
        runtime: &AgentRuntime,
    ) -> Self {
        Self {
            config_dir: config_dir(runtime),
            device,
            tools: None,
            helper: false,
            about: None,
            local_only: false,
            wait: None,
            request,
        }
    }

    /// What the turns after its first one run with. They have texts of their own, and
    /// what this one waited for is no business of theirs.
    pub(crate) fn for_later_turns(&self) -> Self {
        let mut later = self.clone();
        later.request.prompt.clear();
        later.wait = None;
        later
    }

    /// Whether this daemon got the request.
    pub(crate) fn is_of(&self, runtime: &AgentRuntime) -> bool {
        self.config_dir == config_dir(runtime)
    }

    pub(crate) fn read(saved: Option<&str>) -> Option<Self> {
        let mut saved: Self = serde_json::from_str(saved?).ok()?;
        saved.rename_shell(READING_SHELL, reading::SHELL);
        Some(saved)
    }

    pub(crate) fn json(&self) -> String {
        let mut saved = self.clone();
        saved.rename_shell(reading::SHELL, READING_SHELL);
        serde_json::to_string(&saved).expect("turn request serializes")
    }

    fn rename_shell(&mut self, from: &str, to: &str) {
        let tools = self.tools.iter_mut().flatten().filter(|_| self.helper);
        for tool in tools.filter(|tool| *tool == from) {
            *tool = to.into();
        }
    }
}

/// What became of a message that was to be saved, with a code for each refusal.
pub(crate) fn saved(enqueued: Enqueued) -> Result<(), &'static str> {
    Err(match enqueued {
        Enqueued::Saved => return Ok(()),
        Enqueued::ReceiverFull => RECEIVER_FULL,
        Enqueued::ParentEnded => PARENT_ENDED,
        Enqueued::TooDeep => TOO_DEEP,
        Enqueued::SenderFull => SENDER_FULL,
        Enqueued::ChainFull => CHAIN_FULL,
        Enqueued::AlreadyAsked => ALREADY_ASKED,
    })
}

/// Work that Ocean gives to a session. It starts once the session has nothing
/// else to do.
pub(crate) struct NewTask {
    pub(crate) id: AgentTurnId,
    pub(crate) to_session: AgentSessionId,
    /// The turn that sends it, if one does.
    pub(crate) sender: Option<Sender>,
    pub(crate) deadline_ms: Option<i64>,
    pub(crate) not_before_ms: Option<i64>,
    /// See [`SavedRequest`].
    pub(crate) device: Option<String>,
    pub(crate) tools: Option<Vec<String>>,
    pub(crate) about: Option<String>,
    pub(crate) request: AgentTurnRequest,
}

/// A turn that works on a message and sends another one.
pub(crate) struct Sender {
    pub(crate) session_id: SessionId,
    pub(crate) turn_id: RequestId,
    pub(crate) message_id: AgentTurnId,
    /// The message itself, if it is saved only now.
    pub(crate) own: Option<SessionMessage>,
}

/// [`AgentRuntime::stays_local`] of a session whose file can be long.
pub(crate) async fn stays_local(runtime: &AgentRuntime, session: SessionId) -> bool {
    let runtime = runtime.clone();
    let stays = tokio::task::spawn_blocking(move || runtime.stays_local(session));
    stays.await.unwrap_or(true)
}

/// The folder with this daemon's sessions, whatever alias it was given.
pub(crate) fn config_dir(runtime: &AgentRuntime) -> String {
    let dir = runtime.config_dir();
    let real = dir.canonicalize().unwrap_or_else(|_| dir.to_owned());
    real.to_string_lossy().into_owned()
}

/// What becomes of a turn that an earlier daemon left unfinished and that this
/// one does not run: the request to run once more, or how its row ends.
///
/// The session file tells how far the turn got. When it cannot tell, the turn
/// does not run again.
fn after_restart(row: &SessionMessage, runtime: &AgentRuntime) -> Result<SavedRequest, Outcome> {
    let session = match row.to_session {
        Some(id) => runtime.session_detail_optional(id).map_err(|error| {
            tracing::warn!(message_id = %row.id, %error, "session of an unfinished message is unreadable");
            Outcome::interrupted(UNKNOWN_OUTCOME)
        })?,
        None => None,
    };
    let mut turn = None;
    if let Some(session) = &session {
        let newest = session.durable_turn.as_ref();
        let recorded = newest
            .filter(|turn| turn.request_id == row.turn_id)
            .ok_or_else(|| Outcome::interrupted(UNKNOWN_OUTCOME))?;
        let error = session.last_turn_error.as_deref();
        let cut_off =
            session.last_turn_status.as_deref() == Some("interrupted") || error == Some(CANCELLED);
        if let (Some(finished_ms), false) = (recorded.finished_ms, cut_off) {
            return Err(Outcome::Finished {
                state: match error {
                    None => SessionMessageState::Done,
                    Some(_) => SessionMessageState::Failed,
                },
                reason: error.map(|error| PromptResponse::saved_stop_reason(error).into()),
                // Whoever sent the task reads its result from here.
                result: row.from_session.map(|_| last_answer(session)),
                finished_ms,
                of_turn: true,
            });
        }
        turn = Some(recorded);
    }
    if let Some((state, reason)) = row.stopped() {
        return Err(Outcome::ended(state, reason));
    }
    let mut saved = SavedRequest::read(row.body.as_deref())
        .ok_or_else(|| Outcome::interrupted(DAEMON_RESTARTED))?;
    if !saved.is_of(runtime) {
        return Err(Outcome::interrupted(UNKNOWN_OUTCOME));
    }
    let request = saved.request;
    if turn.is_none() {
        // Without a file the turn never started, unless it was in a session
        // that existed or the file is old enough to have been cleaned up.
        let started_ms = row.started_ms.unwrap_or(row.created_ms);
        let age_ms = Utc::now().timestamp_millis() - started_ms;
        if !request.create_if_missing || age_ms >= DAY.as_millis() as i64 {
            return Err(Outcome::interrupted(UNKNOWN_OUTCOME));
        }
    }
    let sent = turn.is_some_and(|turn| turn.accepted_user_boundary.is_some());
    if request.images.is_some() && !sent {
        // The pictures were not saved, neither here nor in the session.
        return Err(Outcome::interrupted(DAEMON_RESTARTED));
    }
    saved.request = match turn {
        None => request,
        Some(turn) => {
            let (quoted, whole) = turn.quoted_request();
            AgentTurnRequest {
                prompt: continuation_prompt(&quoted, whole),
                project_command: None,
                images: None,
                create_if_missing: false,
                model_id: turn.exact_model.clone().or(request.model_id),
                ..request
            }
        }
    };
    Ok(saved)
}

/// The result of a turn whose end only the session file tells.
fn last_answer(session: &SessionDetail) -> String {
    let answer = session.transcript.last();
    let answer = answer.filter(|row| row.role == "assistant");
    let mut turn = turn_failure(RequestId::nil(), session.id, "");
    turn.stdout = answer.map(|row| row.text.clone()).unwrap_or_default();
    saved_result(&turn, session.last_turn_error.clone())
}

/// What a row keeps of how its turn ended. The stop reason is the runtime's
/// own, so a turn stopped at its round limit is `done` with `max_turns`.
fn saved_result(turn: &PromptResponse, error: Option<String>) -> String {
    // The answer comes last, so a long text loses its beginning.
    let text = &turn.stdout;
    let mut start = text.len().saturating_sub(RESULT_TEXT_LIMIT);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    json!({
        "text": &text[start..],
        "error": error,
        "truncated": start > 0,
        "stop_reason": turn.stop_reason,
        "model_rounds": turn.model_rounds,
        "usage": turn.usage,
        "wall_ms": turn.wall_ms,
    })
    .to_string()
}

/// What an earlier daemon left for this one to continue.
pub(crate) struct Owed {
    /// Turns with a row, to be resumed.
    pub(crate) messages: Vec<AgentTurnId>,
    /// The interrupted turns without one.
    pub(crate) continuations: Vec<(SessionId, PendingContinuation)>,
}

pub(crate) struct SessionMessages {
    store: Arc<Mutex<SessionMessageStore>>,
    /// One lock per id now being looked up, admitted or cancelled.
    admissions: Mutex<HashMap<AgentTurnId, Weak<tokio::sync::Mutex<()>>>>,
    /// The messages that have not ended for their callers, each with the turn
    /// that has it, `None` while one waits to be resumed. A turn that is over
    /// leaves only when its session is free.
    unfinished: Mutex<HashMap<AgentTurnId, Option<RequestId>>>,
    /// Outcomes whose row could not be written yet.
    unsaved: Mutex<HashMap<AgentTurnId, Outcome>>,
    /// Sessions whose own turn a restart cut off and that go on with it first.
    interrupted_sessions: Mutex<HashSet<SessionId>>,
    /// Chats a person is taking a turn back from, while the undo waits for the chat
    /// and runs. No queued message of them starts before the undo is over.
    undo_pending: Mutex<HashSet<SessionId>>,
    /// Messages that have been asked to stop and whose turns do not know yet.
    stopping: Mutex<Vec<AgentTurnId>>,
    /// What clients were told last about the chats that wait for a provider.
    pub(crate) told: Mutex<HashMap<SessionId, Shown>>,
    /// What waited when the last daemon ended, until the dispatcher has looked at it:
    /// the hooks hear of what ran out of time meanwhile.
    pub(crate) waited_before: Mutex<Vec<(SessionId, Shown)>>,
    /// Wakes the held requests when a turn has started or ended or its permissions
    /// change, and when a job has ended.
    changed: Arc<Notify>,
    /// Wakes the dispatcher when a message was queued or stopped or has ended, or a
    /// chat is owed a result.
    news: Arc<Notify>,
    /// Calls of the old routes, which start work without a message.
    legacy_calls: AtomicU64,
    #[cfg(test)]
    looks: std::sync::atomic::AtomicUsize,
    /// The commands that go on in the background. Each is a message too.
    pub(crate) jobs: Arc<Jobs>,
    shutdown: CancellationToken,
}

/// Keeps the queued messages of a chat from starting while a person's undo of it is
/// pending. Dropping it lets the dispatcher look again.
pub(crate) struct PendingUndo {
    messages: Arc<SessionMessages>,
    session: SessionId,
}

impl Drop for PendingUndo {
    fn drop(&mut self) {
        lock(&self.messages.undo_pending).remove(&self.session);
        self.messages.news.notify_one();
    }
}

impl SessionMessages {
    fn new(
        store: SessionMessageStore,
        jobs: Option<Place>,
        shutdown: CancellationToken,
    ) -> Arc<Self> {
        let (store, changed) = (Arc::new(Mutex::new(store)), Arc::new(Notify::new()));
        let news = Arc::new(Notify::new());
        let jobs = Jobs::new(
            Arc::clone(&store),
            [&changed, &news].map(Arc::clone),
            jobs,
            shutdown.clone(),
        );
        Arc::new(Self {
            store,
            admissions: Mutex::default(),
            unfinished: Mutex::default(),
            unsaved: Mutex::default(),
            interrupted_sessions: Mutex::default(),
            undo_pending: Mutex::default(),
            stopping: Mutex::default(),
            told: Mutex::default(),
            waited_before: Mutex::default(),
            changed,
            news,
            legacy_calls: AtomicU64::new(0),
            #[cfg(test)]
            looks: Default::default(),
            jobs,
            shutdown,
        })
    }

    #[cfg(test)]
    pub(crate) fn in_memory(shutdown: CancellationToken) -> Arc<Self> {
        let store = SessionMessageStore::open_in_memory().expect("in-memory session messages");
        Self::new(store, None, shutdown)
    }

    /// Open the store and decide about every turn that a previous daemon left
    /// unfinished. Call after the session files were reconciled and before
    /// serving. Returns what is to be continued once this daemon runs.
    pub(crate) async fn open(
        path: &Path,
        runtime: &Arc<AgentRuntime>,
        jobs: Option<Place>,
        shutdown: CancellationToken,
    ) -> anyhow::Result<(Arc<Self>, Owed)> {
        let store = SessionMessageStore::open(path)
            .with_context(|| format!("opening session messages in {}", path.display()))?;
        let messages = Self::new(store, jobs, shutdown);
        let mut owed = Owed {
            messages: Vec::new(),
            continuations: Vec::new(),
        };
        // No turn runs yet, so a wake that had begun is over.
        let now = Utc::now().timestamp_millis();
        let again = messages.with_store(move |store| store.cut_off_wakes(now));
        again.await.context("planning to wake chats again")?;
        // A turn with a row continues by its row or not at all. After a wake comes
        // another one.
        for (session_id, continuation) in runtime.pending_continuations() {
            let turn_id = continuation.request_id;
            let row = messages.with_store(move |store| store.get(turn_id)).await;
            if runtime.was_wake(session_id, turn_id) {
                let again = messages.wake_again(session_id, turn_id).await;
                again.context("planning to wake a chat again")?;
            } else if row.context("reading a session message")?.is_none() {
                lock(&messages.interrupted_sessions).insert(session_id);
                owed.continuations.push((session_id, continuation));
                continue;
            }
            let lease = runtime.session_operation(session_id).await;
            let cleared = runtime.clear_pending_continuation_with_lease(&lease, turn_id, None);
            if let Err(error) = cleared {
                tracing::warn!(message_id = %turn_id, %error, "could not clear the continuation of a message");
            }
        }
        let waits = messages.provider_waits().await;
        let waits = waits.context("reading what waits for a provider")?;
        let chat = |row: &SessionMessage| Some((row.to_session?, provider_wait::shown(row)?));
        *lock(&messages.waited_before) = waits.iter().filter_map(chat).collect();
        // What ran out of time meanwhile does not go on.
        let due = messages.due().await;
        due.context("reading the deadlines of session messages")?;
        let running = messages.with_store(|store| store.running()).await;
        for row in running.context("reading unfinished session messages")? {
            let id = AgentTurnId(row.id);
            // Read it again: the end of another one may have stopped it.
            let row = messages.with_store(move |store| store.get(id.0)).await;
            let Some(row) = row.context("reading a session message")? else {
                continue;
            };
            if messages.reconcile(row, runtime).await.is_some() {
                lock(&messages.unfinished).insert(id, None);
                owed.messages.push(id);
            }
        }
        let (jobs, runtime) = (Arc::clone(&messages.jobs), Arc::clone(runtime));
        let adopted = tokio::task::spawn_blocking(move || jobs.adopt(&runtime)).await;
        adopted?.context("reading the jobs of an earlier daemon")?;
        Ok((messages, owed))
    }

    /// Outcomes still waiting to be saved, for `/health`.
    pub(crate) fn writes_pending(&self) -> usize {
        lock(&self.unsaved).len()
    }

    pub(crate) fn count_legacy_call(&self) {
        self.legacy_calls.fetch_add(1, Ordering::Relaxed);
    }

    /// Calls of `POST /v1/prompt` and `POST /v1/requests` so far, for `/health`.
    pub(crate) fn legacy_calls(&self) -> u64 {
        self.legacy_calls.load(Ordering::Relaxed)
    }

    pub(crate) async fn with_store<T: Send + 'static>(
        &self,
        work: impl FnOnce(&SessionMessageStore) -> Result<T, RoomStoreError> + Send + 'static,
    ) -> anyhow::Result<T> {
        let store = Arc::clone(&self.store);
        Ok(tokio::task::spawn_blocking(move || work(&lock(&store))).await??)
    }

    /// One short read now, for a call that cannot wait (`explicit_permission_preview`).
    pub(crate) fn read_now<T>(
        &self,
        work: impl FnOnce(&SessionMessageStore) -> Result<T, RoomStoreError>,
    ) -> Result<T, RoomStoreError> {
        work(&lock(&self.store))
    }

    async fn write(self: &Arc<Self>, id: AgentTurnId, outcome: Outcome) -> anyhow::Result<()> {
        let messages = Arc::clone(self);
        self.with_store(move |store| {
            match outcome {
                Outcome::Finished {
                    state,
                    reason,
                    result,
                    finished_ms,
                    of_turn,
                } => {
                    let (reason, result) = (reason.as_deref(), result.as_deref());
                    let beneath = match of_turn {
                        true => store.end_turn(id.0, state, reason, result, finished_ms)?,
                        false => store.finish(id.0, state, reason, result, finished_ms)?,
                    };
                    messages.pass_on(&beneath);
                }
                Outcome::PutBack { cut_off } => {
                    let cut_off = cut_off.then_some(DAEMON_RESTARTED);
                    let beneath = store.put_back(id.0, cut_off, Utc::now().timestamp_millis())?;
                    messages.pass_on(&beneath);
                }
                Outcome::Refused => store.delete(id.0)?,
            }
            messages.news.notify_one();
            Ok(())
        })
        .await
    }

    /// Queue work for a session. The error says why it is not queued.
    pub(crate) async fn enqueue(
        self: &Arc<Self>,
        task: NewTask,
        runtime: &AgentRuntime,
    ) -> Result<(), &'static str> {
        let id = task.id;
        let to_session = Some(task.to_session.0);
        let request = AgentTurnRequest {
            session_id: Some(task.to_session),
            ..without_secrets(&task.request)
        };
        let body_hash = body_hash(&serde_json::to_vec(&request).expect("turn request serializes"));
        let client_type = request.client_type.clone();
        let sender = task.sender.as_ref();
        let body = SavedRequest {
            tools: task.tools,
            helper: sender.is_some(),
            about: task.about,
            // What a chat gives to another one is a part of it, and stays where it stays.
            local_only: match sender.map(|sender| sender.session_id) {
                Some(session) => stays_local(runtime, session).await,
                None => false,
            },
            ..SavedRequest::new(request, task.device, runtime)
        };
        // The turns after the first one have a text of their own.
        let settings = sender.is_some().then(|| body.for_later_turns().json());
        let row = SessionMessage {
            body_hash,
            from_label: client_type.unwrap_or_else(|| UNKNOWN_CLIENT.into()),
            body: Some(body.json()),
            settings,
            from_session: sender.map(|sender| sender.session_id),
            from_turn: sender.map(|sender| sender.turn_id),
            parent_id: sender.map(|sender| sender.message_id.0),
            deadline_ms: task.deadline_ms,
            not_before_ms: task.not_before_ms,
            ..SessionMessage::new(id.0, to_session, Utc::now().timestamp_millis())
        };
        let own = task.sender.and_then(|sender| sender.own);
        let messages = Arc::clone(self);
        let enqueued = self.with_store(move |store| {
            let enqueued = match row.from_session {
                Some(_) => store.send(&row, own.as_ref(), &helpers::LIMITS)?,
                None => store.enqueue(&row, MAX_QUEUED)?,
            };
            messages.news.notify_one();
            Ok(enqueued)
        });
        match enqueued.await {
            Ok(enqueued) => saved(enqueued),
            Err(error) => {
                tracing::warn!(message_id = %id, %error, "could not queue a message");
                Err(NOT_SAVED)
            }
        }
    }

    /// Ask messages to stop, with all beneath them. Returns those that had not
    /// been asked before.
    async fn stop(self: &Arc<Self>, which: StopMessages) -> anyhow::Result<Vec<SessionMessage>> {
        let messages = Arc::clone(self);
        let now = Utc::now().timestamp_millis();
        self.with_store(move |store| {
            let stopped = store.stop(which, now)?;
            messages.pass_on(&stopped);
            Ok(stopped)
        })
        .await
    }

    /// [`Self::stop`] for a caller that tells its own turn, whether this is saved
    /// or not.
    pub(crate) async fn try_stop(self: &Arc<Self>, which: StopMessages) -> bool {
        let stopped = self.stop(which).await;
        if let Err(error) = &stopped {
            tracing::warn!(?which, %error, "could not save that messages are cancelled");
        }
        stopped.is_ok()
    }

    /// Show callers which messages were stopped, and leave the turns that still
    /// run to the dispatcher. Call it where the stop is saved, because the caller
    /// of that may be gone afterwards.
    fn pass_on(&self, stopped: &[SessionMessage]) {
        if stopped.is_empty() {
            return;
        }
        let running = stopped.iter().filter(|row| row.state.is_open());
        lock(&self.stopping).extend(running.map(|row| AgentTurnId(row.id)));
        self.tell_all();
    }

    /// Something about a message is new: for callers who wait, and for the dispatcher.
    pub(crate) fn tell_all(&self) {
        self.changed.notify_waiters();
        self.news.notify_one();
    }

    /// Stop a message with all beneath it. Nothing happens when it has ended.
    pub(crate) async fn cancel(self: &Arc<Self>, id: AgentTurnId) -> anyhow::Result<()> {
        // The row of a turn that is being admitted may not be there yet.
        let _admission = self.admission(id).await;
        self.stop(StopMessages::Message(id.0)).await.map(drop)
    }

    /// A message once it has ended, if that is soon.
    pub(crate) async fn end_of(&self, id: AgentTurnId, limit: Duration) -> Option<SessionMessage> {
        let ended = async {
            loop {
                let changed = self.changed.notified();
                let row = self.lookup(id).await.ok()??;
                if !row.state.is_open() {
                    return Some(row);
                }
                changed.await;
            }
        };
        tokio::time::timeout(limit, ended).await.ok()?
    }

    /// Wait until there may be something to do since the last call. For the
    /// dispatcher only.
    pub(crate) async fn news(&self) {
        self.news.notified().await;
    }

    /// Whether a session is still to go on with the turn that a restart cut off.
    pub(crate) fn is_interrupted(&self, session_id: SessionId) -> bool {
        lock(&self.interrupted_sessions).contains(&session_id)
    }

    /// The session has gone on with that turn, or never will.
    pub(crate) fn continued(&self, session_id: SessionId) {
        lock(&self.interrupted_sessions).remove(&session_id);
        self.news.notify_one();
    }

    /// A person's undo of `session` is pending: it waits for the chat, then runs.
    /// While the marker lives, the dispatcher starts no queued message of the chat,
    /// which would run on what the person takes back.
    pub(crate) fn undo_pending(self: &Arc<Self>, session: SessionId) -> PendingUndo {
        lock(&self.undo_pending).insert(session);
        PendingUndo {
            messages: Arc::clone(self),
            session,
        }
    }

    /// Whether a person's undo of the chat is pending, before its next queued message.
    pub(crate) fn is_undo_pending(&self, session: SessionId) -> bool {
        lock(&self.undo_pending).contains(&session)
    }

    /// Whether all that is known about a message is in its row.
    pub(crate) fn is_saved(&self, id: AgentTurnId) -> bool {
        !lock(&self.unsaved).contains_key(&id)
    }

    /// The messages whose turns are still to be told that they stop.
    pub(crate) fn take_stopping(&self) -> Vec<AgentTurnId> {
        mem::take(&mut lock(&self.stopping))
    }

    /// Stop what is past its deadline, and tell what may start.
    pub(crate) async fn due(self: &Arc<Self>) -> anyhow::Result<DueMessages> {
        #[cfg(test)]
        self.looks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let messages = Arc::clone(self);
        self.with_store(move |store| {
            let due = store.due(Utc::now().timestamp_millis())?;
            messages.pass_on(&due.stopped);
            if due.ended {
                messages.changed.notify_waiters();
            }
            Ok(due)
        })
        .await
    }

    /// Save how a turn ended. If that fails, keep it in memory and retry until
    /// it is saved, without holding the caller up. Returns whether it is saved.
    async fn settle(self: &Arc<Self>, id: AgentTurnId, outcome: Outcome) -> bool {
        let Err(error) = self.write(id, outcome.clone()).await else {
            return true;
        };
        tracing::warn!(message_id = %id, %error, "could not save a message outcome; retrying");
        lock(&self.unsaved).insert(id, outcome.clone());
        let messages = Arc::clone(self);
        tokio::spawn(async move {
            let mut delay = FIRST_RETRY;
            loop {
                tokio::time::sleep(delay).await;
                if messages.write(id, outcome.clone()).await.is_ok() {
                    break;
                }
                delay = (delay * 2).min(LAST_RETRY);
            }
            lock(&messages.unsaved).remove(&id);
        });
        false
    }

    /// [`Self::settle`] a row whose turn does not run in this daemon.
    pub(crate) async fn end(self: &Arc<Self>, id: AgentTurnId, outcome: Outcome) {
        self.settle(id, outcome).await;
        self.release(id);
    }

    /// Show callers how a message ended, and wake those who wait for it.
    fn release(&self, id: AgentTurnId) {
        lock(&self.unfinished).remove(&id);
        self.changed.notify_waiters();
    }

    /// End a row whose turn could not be resumed.
    pub(crate) async fn interrupt(self: &Arc<Self>, id: AgentTurnId) {
        let outcome = self.interrupted(id).await;
        self.end(id, outcome).await;
    }

    /// How a row ends that is not resumed.
    async fn interrupted(&self, id: AgentTurnId) -> Outcome {
        match self.saved_stop(id).await {
            Some((state, reason)) => Outcome::ended(state, reason),
            None => Outcome::interrupted(DAEMON_RESTARTED),
        }
    }

    /// How a message ends that somebody asked to stop, if that is saved.
    async fn saved_stop(&self, id: AgentTurnId) -> Option<(SessionMessageState, &'static str)> {
        match self.with_store(move |store| store.get(id.0)).await {
            Ok(row) => row?.stopped(),
            Err(error) => {
                tracing::warn!(message_id = %id, %error, "could not tell who cancelled a turn");
                None
            }
        }
    }

    /// Decide [`after_restart`] about a row, and end it unless its turn is to
    /// be resumed with the returned request.
    async fn reconcile(
        self: &Arc<Self>,
        row: SessionMessage,
        runtime: &Arc<AgentRuntime>,
    ) -> Option<SavedRequest> {
        let id = AgentTurnId(row.id);
        let wake = row.to_session.filter(|_| row.woken);
        let turn = row.turn_id;
        let runtime = Arc::clone(runtime);
        let decided = tokio::task::spawn_blocking(move || after_restart(&row, &runtime)).await;
        match decided.unwrap_or_else(|_| Err(Outcome::interrupted(UNKNOWN_OUTCOME))) {
            Ok(request) => Some(request),
            // After a wake that was cut off comes another one.
            Err(Outcome::Finished {
                state: SessionMessageState::Interrupted,
                ..
            }) if wake.is_some() => {
                let session = wake.unwrap_or_default();
                if let Err(error) = self.wake_again(session, turn).await {
                    tracing::warn!(message_id = %id, %error, "results may come with the next turn");
                }
                self.end(id, Outcome::PutBack { cut_off: true }).await;
                None
            }
            Err(outcome) => {
                self.end(id, outcome).await;
                None
            }
        }
    }

    /// The request that resumes this unfinished row, decided as of now. `None`
    /// once the row has ended, such as when its session has a newer turn.
    pub(crate) async fn owed(
        self: &Arc<Self>,
        id: AgentTurnId,
        runtime: &Arc<AgentRuntime>,
    ) -> Option<SavedRequest> {
        match self.lookup(id).await {
            Ok(Some(row)) if row.state == SessionMessageState::Running => {
                self.reconcile(row, runtime).await
            }
            Ok(_) => None,
            Err(error) => {
                tracing::warn!(message_id = %id, %error, "could not look up a message to resume");
                self.interrupt(id).await;
                None
            }
        }
    }

    /// [`Self::owed`], with the right to admit the turn. The caller holds the
    /// lease of the row's session.
    pub(crate) async fn claim_resume(
        self: &Arc<Self>,
        id: AgentTurnId,
        runtime: &Arc<AgentRuntime>,
    ) -> Option<(SavedRequest, MessageClaim)> {
        let admission = self.admission(id).await;
        let request = self.owed(id, runtime).await?;
        let claim = MessageClaim {
            turn_id: AgentTurnId::new_v4(),
            unattended: request.request.on_restart.is_some(),
            ..self.claim_with(id, Start::Resumed, Some(&request), admission)
        };
        Some((request, claim))
    }

    /// The request of a queued message or of one that waits for a provider, with the
    /// right to admit its next turn. The caller holds the lease of its session. `None`
    /// when it no longer waits.
    pub(crate) async fn claim_due(
        self: &Arc<Self>,
        id: AgentTurnId,
        runtime: &Arc<AgentRuntime>,
    ) -> anyhow::Result<Option<(SavedRequest, MessageClaim)>> {
        let admission = self.admission(id).await;
        let row = self.lookup(id).await?;
        let is_due = |row: &SessionMessage| match row.state {
            SessionMessageState::Queued => true,
            SessionMessageState::Waiting => row.not_before_ms.is_some(),
            _ => false,
        };
        let Some(row) = row.filter(is_due) else {
            return Ok(None);
        };
        let saved = SavedRequest::read(row.body.as_deref());
        // On a copy of the database it is not this daemon's to run.
        let Some(saved) = saved.filter(|saved| saved.is_of(runtime)) else {
            self.end(id, Outcome::interrupted(UNKNOWN_OUTCOME)).await;
            return Ok(None);
        };
        if row.state == SessionMessageState::Waiting {
            let claim = self.claim_wait(&row, &saved, runtime, admission).await;
            return Ok(match claim {
                Ok(claim) => Some((saved, claim)),
                Err(outcome) => {
                    self.end(id, outcome).await;
                    None
                }
            });
        }
        let resume = saved.request.on_restart == Some(OnRestart::Resume);
        let claim = MessageClaim {
            unattended: true,
            ..self.claim_with(id, Start::Queued { resume }, Some(&saved), admission)
        };
        Ok(Some((saved, claim)))
    }

    /// The right to admit a turn that somebody follows, under the id of its message and
    /// with what was `saved` about it.
    fn claim_with(
        self: &Arc<Self>,
        id: AgentTurnId,
        start: Start,
        saved: Option<&SavedRequest>,
        admission: OwnedMutexGuard<()>,
    ) -> MessageClaim {
        MessageClaim {
            messages: Arc::clone(self),
            id,
            turn_id: id,
            start,
            tools: saved.and_then(|saved| saved.tools.clone()),
            local_only: saved.is_some_and(|saved| saved.local_only),
            wait: saved.and_then(|saved| saved.wait.clone()),
            unattended: false,
            helper: saved.is_some_and(|saved| saved.helper),
            _admission: admission,
        }
    }

    /// The right to go on with a message in this turn, for which a wake has begun
    /// ([`SessionMessageStore::begin_wake`]). `task` has the settings of the message, if it
    /// has its own; that of a chat takes those of the chat.
    pub(crate) async fn claim_wake(
        self: &Arc<Self>,
        id: AgentTurnId,
        turn_id: AgentTurnId,
        task: Option<&SavedRequest>,
    ) -> MessageClaim {
        let admission = self.admission(id).await;
        MessageClaim {
            turn_id,
            unattended: task.is_some(),
            ..self.claim_with(id, Start::Woken, task, admission)
        }
    }

    /// The turn of a message that was asked to stop. Waits while it is being
    /// admitted. `None` when none runs. One that waits to be resumed has then
    /// ended.
    pub(crate) async fn turn_to_stop(self: &Arc<Self>, id: AgentTurnId) -> Option<RequestId> {
        let _admission = self.admission(id).await;
        let running = lock(&self.unfinished).get(&id).copied()?;
        if running.is_none() {
            self.interrupt(id).await;
        }
        running
    }

    /// Stop the message of this id while no turn of it runs. If it waits for a provider,
    /// that is over and what it has sent goes on, also when the caller repeats this; any
    /// other one stops with all beneath it. False when there is nothing to stop.
    async fn stop_resting(self: &Arc<Self>, id: RequestId) -> bool {
        match self.stop_wait(id).await {
            Ok(true) => true,
            Ok(false) => {
                let stopped = self.stop(StopMessages::Message(id)).await;
                stopped.is_ok_and(|stopped| !stopped.is_empty())
            }
            Err(error) => {
                tracing::warn!(request_id = %id, %error, "could not look up what waits");
                false
            }
        }
    }

    /// Save that a caller cancels this turn, so that no restart resumes it, and
    /// with it all that its session has running or waiting. Waits while the turn
    /// is being admitted. A resumed turn goes by its own id and by that of its
    /// message. One without a message has its session in the request list.
    /// Returns the turn to stop. `None` when none runs: the message was queued, waited
    /// to go on or for a provider, and no longer does.
    pub(crate) async fn stop_turn(
        self: &Arc<Self>,
        turn_id: RequestId,
        session_id: Option<SessionId>,
    ) -> Option<RequestId> {
        let _admission = self.admission(AgentTurnId(turn_id)).await;
        let message = lock(&self.unfinished)
            .iter()
            .find(|(id, turn)| id.0 == turn_id || **turn == Some(turn_id))
            .map(|(id, _)| *id);
        let Some(id) = message else {
            let Some(session_id) = session_id else {
                // No turn of this id runs. It can be that of a message.
                return match self.stop_resting(turn_id).await {
                    true => None,
                    false => Some(turn_id),
                };
            };
            // The turn has no row, so it need not wait for the table.
            let messages = Arc::clone(self);
            tokio::spawn(async move {
                messages.try_stop(StopMessages::Session(session_id)).await;
            });
            return Some(turn_id);
        };
        // A resumed turn is admitted under the id of its message.
        let _resumed = if id.0 == turn_id {
            None
        } else {
            Some(self.admission(id).await)
        };
        let Some(running) = lock(&self.unfinished).get(&id).copied() else {
            return Some(turn_id);
        };
        if !self.try_stop(StopMessages::SessionOf(id.0)).await {
            return Some(running.unwrap_or(turn_id));
        }
        if running.is_none() {
            self.interrupt(id).await;
        }
        running
    }

    /// For the permission policy of a turn that has a row.
    pub(crate) fn permission_hook(self: &Arc<Self>) -> PermissionWaitHook {
        let messages = Arc::clone(self);
        PermissionWaitHook {
            room: None,
            tell: Box::new(move |_| messages.changed.notify_waiters()),
        }
    }

    /// Clear old results and remove old rows, now and then every day.
    pub(crate) async fn clean_up_daily(self: Arc<Self>) {
        loop {
            let now = Utc::now();
            let before = |days: u32| (now - DAY * days).timestamp_millis();
            let (results, rows) = (before(RESULT_DAYS), before(ROW_DAYS));
            let at = now.timestamp_millis();
            // A note that nobody read in `NOTE_DAYS` days goes as well.
            let cleaned = self.with_store(move |store| {
                store.clean_up(results, rows)?;
                store.expire_notes(at).map(drop)
            });
            if let Err(error) = cleaned.await {
                tracing::warn!(%error, "could not clean up old messages");
            }
            self.jobs.clean_up().await;
            tokio::select! {
                () = self.shutdown.cancelled() => return,
                () = tokio::time::sleep(DAY) => {}
            }
        }
    }

    /// The row as callers see it: with an outcome that is not saved yet, and
    /// running until the turn has given its session up. Fails while the row of a
    /// refused turn is still to be removed.
    async fn lookup(&self, id: AgentTurnId) -> anyhow::Result<Option<SessionMessage>> {
        // Before the row: a retry writes the row first and forgets the outcome
        // after it, so the other order can miss both.
        let unsaved = lock(&self.unsaved).get(&id).cloned();
        let mut row = self.with_store(move |store| store.get(id.0)).await?;
        // After the row, which gets its final state before the session is free.
        let unfinished = lock(&self.unfinished).contains_key(&id);
        match (&mut row, unsaved) {
            (_, Some(Outcome::Refused)) => anyhow::bail!("a refused turn still has its row"),
            (Some(row), _) if unfinished => {
                row.state = SessionMessageState::Running;
                (row.reason, row.result, row.finished_ms) = (None, None, None);
            }
            (
                Some(row),
                Some(Outcome::Finished {
                    state,
                    reason,
                    result,
                    finished_ms,
                    ..
                }),
            ) => {
                (row.state, row.reason, row.result) = (state, reason, result);
                row.finished_ms = Some(finished_ms);
            }
            _ => {}
        }
        Ok(row)
    }

    /// Wait until nobody admits or cancels a turn with this id, and keep others
    /// from it until the guard is dropped.
    async fn admission(&self, id: AgentTurnId) -> OwnedMutexGuard<()> {
        let admission = {
            let mut admissions = lock(&self.admissions);
            admissions.retain(|_, admission| admission.strong_count() > 0);
            let entry = admissions.entry(id).or_default();
            entry.upgrade().unwrap_or_else(|| {
                let admission = Arc::default();
                *entry = Arc::downgrade(&admission);
                admission
            })
        };
        admission.lock_owned().await
    }

    /// Look a message id up. Waits while another request with the same id is
    /// being admitted, so a repeat gets that request's answer.
    pub(crate) async fn claim(
        self: &Arc<Self>,
        id: AgentTurnId,
        submission: &TurnSubmission,
        requests: &RequestRegistry,
    ) -> Claim {
        let admission = self.admission(id).await;
        let session_id = submission.request.session_id;
        let row = match self.lookup(id).await {
            Ok(row) => row,
            Err(error) => {
                tracing::warn!(message_id = %id, %error, "could not look up a message id");
                let status = StatusCode::SERVICE_UNAVAILABLE;
                return Claim::refused(status, id, session_id, LOOKUP_FAILED);
            }
        };
        match row {
            Some(row) if row.body_hash != submission.body_hash => {
                Claim::refused(StatusCode::CONFLICT, id, session_id, CONFLICT)
            }
            Some(row) => Claim::repeated(&row),
            // The id names a turn that was sent without one.
            None if requests.read().await.contains_key(&id.0) => {
                Claim::refused(StatusCode::CONFLICT, id, session_id, CONFLICT)
            }
            None => {
                let start = Start::New(NewMessage {
                    body_hash: submission.body_hash.clone(),
                    resumable: resumable(&submission.request),
                });
                Claim::New(self.claim_with(id, start, None, admission))
            }
        }
    }
}

pub(crate) enum Claim {
    New(MessageClaim),
    /// The answer to a repeat, a conflicting id, or a store that cannot tell.
    Answered(StatusCode, Box<AgentTurnResponse>),
}

impl Claim {
    fn refused(
        status: StatusCode,
        id: AgentTurnId,
        session_id: Option<AgentSessionId>,
        code: &str,
    ) -> Self {
        let session_id = session_id.unwrap_or_else(AgentSessionId::new_v4);
        let response = AgentTurnResponse::refused(id, session_id, code);
        Self::Answered(status, Box::new(response))
    }

    /// The first answer again, with the state the turn has reached since.
    fn repeated(row: &SessionMessage) -> Self {
        let turn_id = AgentTurnId(row.turn_id);
        let session_id = AgentSessionId(row.to_session.unwrap_or_default());
        let response = AgentTurnResponse {
            status: match row.state {
                SessionMessageState::Queued => AgentTurnStatus::Queued,
                // Its turn has ended, and the one that goes on has another id.
                SessionMessageState::Waiting if row.not_before_ms.is_some() => {
                    AgentTurnStatus::Failed
                }
                SessionMessageState::Running | SessionMessageState::Waiting => {
                    AgentTurnStatus::Running
                }
                SessionMessageState::Done => AgentTurnStatus::Completed,
                SessionMessageState::Cancelled => AgentTurnStatus::Cancelled,
                SessionMessageState::Failed | SessionMessageState::Interrupted => {
                    AgentTurnStatus::Failed
                }
            },
            repeated: true,
            ..AgentTurnResponse::accepted(turn_id, session_id)
        };
        Self::Answered(StatusCode::OK, Box::new(response))
    }
}

/// Whether a restart resumes this turn. A program that says nothing may continue
/// the work itself, so it gets no second turn. What a person wrote goes on, as it
/// does without a `message_id`.
pub(crate) fn goes_on(request: &AgentTurnRequest) -> bool {
    match request.on_restart {
        Some(OnRestart::Resume) => true,
        Some(OnRestart::Stop) => false,
        None => ocean_core::clients::client(request.client_type.as_deref()).person,
    }
}

/// What is saved of a request that [`goes_on`].
pub(crate) fn resumable(request: &AgentTurnRequest) -> Option<Box<AgentTurnRequest>> {
    goes_on(request).then(|| Box::new(kept(request)))
}

/// What later turns may know of a request. Leaves out the caller's pictures: an empty
/// list tells that there were some.
pub(crate) fn kept(request: &AgentTurnRequest) -> AgentTurnRequest {
    let images = request.images.as_deref().unwrap_or_default();
    AgentTurnRequest {
        images: (!images.is_empty()).then(Vec::new),
        ..without_secrets(request)
    }
}

/// The request without the caller's id, secret and client state.
fn without_secrets(request: &AgentTurnRequest) -> AgentTurnRequest {
    AgentTurnRequest {
        message_id: None,
        decision_token: None,
        client_context: None,
        ..request.clone()
    }
}

/// A turn with a row on its way through admission. Repeats and cancels of its
/// id wait until it is dropped.
pub(crate) struct MessageClaim {
    messages: Arc<SessionMessages>,
    id: AgentTurnId,
    turn_id: AgentTurnId,
    start: Start,
    /// See [`SavedRequest`].
    tools: Option<Vec<String>>,
    local_only: bool,
    wait: Option<Wait>,
    unattended: bool,
    helper: bool,
    _admission: OwnedMutexGuard<()>,
}

/// What the turn is to its message.
enum Start {
    /// The first one, of a message that has no row yet.
    New(NewMessage),
    /// The first one, of a queued message that a restart may `resume` later.
    Queued { resume: bool },
    /// One more, after a restart.
    Resumed,
    /// One more, when a provider may answer again. It goes on `after` this row of
    /// the session, and a restart may `resume` it.
    GoesOn { after: Option<usize>, resume: bool },
    /// One more, for the results of what an earlier one sent. Its row has it already.
    Woken,
}

struct NewMessage {
    body_hash: String,
    resumable: Option<Box<AgentTurnRequest>>,
}

impl MessageClaim {
    /// The id of the turn: the message's own, or a new one for a resumed turn.
    pub(crate) fn turn_id(&self) -> AgentTurnId {
        self.turn_id
    }

    /// Whether nobody answers the turn's questions: Ocean starts it itself, for a
    /// program. A person still has the chat of the message.
    pub(crate) fn unattended(&self) -> bool {
        self.unattended
    }

    /// Whether the turn is one of a helper, on a task of another session.
    pub(crate) fn helper(&self) -> bool {
        self.helper
    }

    pub(crate) fn message_id(&self) -> AgentTurnId {
        self.id
    }

    /// Whether Ocean starts this turn because its time has come, and not because a
    /// restart cut another one off.
    pub(crate) fn is_due(&self) -> bool {
        matches!(self.start, Start::Queued { .. } | Start::GoesOn { .. })
    }

    /// Whether it goes on with the turn before it, which no provider could serve.
    pub(crate) fn has_waited(&self) -> bool {
        matches!(self.start, Start::GoesOn { .. })
    }

    /// Whether the chat that sent it stays on its owner's own computers.
    pub(crate) fn local_only(&self) -> bool {
        self.local_only
    }

    /// Whether the turn is a wake that goes on with the message.
    pub(crate) fn is_wake(&self) -> bool {
        matches!(self.start, Start::Woken)
    }

    /// All the tools that the turn may use, if that was saved with the message:
    /// what was saved, less what its agent no longer lists.
    pub(crate) fn tools(&self, agent: Option<&[String]>) -> Option<Vec<String>> {
        let mut tools = self.tools.clone()?;
        if let Some(agent) = agent {
            tools.retain(|tool| agent.contains(tool));
        }
        Some(tools)
    }

    /// Write the row of the turn as it was `admitted`, sent by this connected
    /// device if by any. The caller holds the session lease and has not recorded the turn yet. On an error nothing may
    /// run.
    pub(crate) async fn record(
        &self,
        admitted: &PromptRequest,
        device: Option<String>,
        runtime: &AgentRuntime,
    ) -> Result<RunningMessage, &'static str> {
        let now = Utc::now().timestamp_millis();
        let (id, turn_id) = (self.id.0, self.turn_id.0);
        let mut running = RunningMessage {
            messages: Arc::clone(&self.messages),
            id: self.id,
            refusal: match self.start {
                Start::New(_) => Outcome::Refused,
                Start::Queued { .. } => Outcome::not_admitted(TURN_ADMISSION_FAILED),
                Start::GoesOn { .. } => Outcome::not_admitted(TURN_ADMISSION_FAILED).after_a_turn(),
                Start::Resumed => Outcome::interrupted(DAEMON_RESTARTED),
                Start::Woken => Outcome::PutBack { cut_off: false },
            },
            // There is no row to settle yet.
            settled: true,
            free_again_ms: None,
        };
        lock(&self.messages.unfinished).insert(self.id, Some(turn_id));
        let saved = match &self.start {
            Start::New(new) => {
                let body = new.resumable.as_deref().map(|request| {
                    let request = AgentTurnRequest {
                        session_id: admitted.session_id.map(AgentSessionId),
                        create_if_missing: admitted.create_if_missing,
                        prompt: admitted.prompt.clone(),
                        project_command: None,
                        cwd: admitted.cwd.clone(),
                        client_type: admitted.client_type.clone(),
                        ..request.clone()
                    };
                    SavedRequest::new(request, device, runtime)
                });
                let client_type = admitted.client_type.as_deref();
                let row = SessionMessage {
                    body_hash: new.body_hash.clone(),
                    from_label: client_type.unwrap_or(UNKNOWN_CLIENT).to_owned(),
                    state: SessionMessageState::Running,
                    started_ms: Some(now),
                    body: body.map(|body| body.json()),
                    ..SessionMessage::new(id, admitted.session_id, now)
                };
                let insert = move |store: &SessionMessageStore| store.insert(&row).map(|()| true);
                self.messages.with_store(insert).await
            }
            Start::Queued { resume } => {
                let resume = *resume;
                let start = move |store: &SessionMessageStore| store.start(id, resume, now);
                self.messages.with_store(start).await
            }
            Start::Resumed => {
                let resume = move |store: &SessionMessageStore| store.resume(id, turn_id, now);
                self.messages.with_store(resume).await
            }
            Start::Woken => {
                let is_woken = move |store: &SessionMessageStore| store.is_woken(id, turn_id);
                self.messages.with_store(is_woken).await
            }
            Start::GoesOn { resume, .. } => {
                let resume = *resume;
                let deadline_ms = self.wait.as_ref().and_then(Wait::deadline_ms);
                let go_on = move |store: &SessionMessageStore| {
                    store.go_on(id, turn_id, resume, deadline_ms, now)
                };
                self.messages.with_store(go_on).await
            }
        };
        self.messages.changed.notify_waiters();
        match saved {
            Ok(true) => {
                running.settled = false;
                Ok(running)
            }
            Ok(false) => Err(ENDED),
            saved => {
                tracing::warn!(message_id = %id, ?saved, "could not save a message; turn refused");
                Err(NOT_SAVED)
            }
        }
    }
}

/// The saved row of a turn that has not ended. Settle it under the session
/// lease, so the next turn cannot replace the session file's record first.
///
/// Drop it after the lease: callers learn only then that the turn has ended, and
/// they may send the session's next one at once.
pub(crate) struct RunningMessage {
    messages: Arc<SessionMessages>,
    id: AgentTurnId,
    /// What becomes of the row when admission refuses the turn after all.
    refusal: Outcome,
    settled: bool,
    /// When a provider may answer again, if a limit is all that stopped the turn.
    pub(crate) free_again_ms: Option<i64>,
}

impl RunningMessage {
    /// Send this task for a turn, and get the message of that turn, which is saved with
    /// it. The error says why nothing was saved.
    pub(crate) async fn begin_with(
        messages: &Arc<SessionMessages>,
        task: NewTask,
        runtime: &AgentRuntime,
    ) -> Result<Option<Self>, &'static str> {
        let own = task.sender.as_ref().and_then(|sender| sender.own.as_ref());
        let own = own.map(|own| (AgentTurnId(own.id), own.turn_id));
        // From now on a stop of the turn finds the message.
        if let Some((id, turn_id)) = own {
            lock(&messages.unfinished).insert(id, Some(turn_id));
        }
        let sent = messages.enqueue(task, runtime).await;
        if let (Some((id, _)), Err(_)) = (own, sent) {
            messages.release(id);
        }
        sent?;
        Ok(own.map(|(id, _)| Self {
            messages: Arc::clone(messages),
            id,
            refusal: Outcome::interrupted(DAEMON_RESTARTED),
            settled: false,
            free_again_ms: None,
        }))
    }

    pub(crate) fn id(&self) -> AgentTurnId {
        self.id
    }

    /// The row of a turn that has none yet. `request` is what a restart goes on with.
    pub(crate) fn row(
        session: SessionId,
        turn: RequestId,
        client: &str,
        request: Option<AgentTurnRequest>,
        device: Option<String>,
        runtime: &AgentRuntime,
    ) -> SessionMessage {
        let now = Utc::now().timestamp_millis();
        let body = request.map(|request| SavedRequest::new(request, device, runtime));
        SessionMessage {
            from_label: client.to_owned(),
            state: SessionMessageState::Running,
            started_ms: Some(now),
            body: body.map(|body| body.json()),
            ..SessionMessage::new(turn, Some(session), now)
        }
    }

    pub(crate) async fn finish(&mut self, result: &PromptResponse) {
        if self.settled {
            // The message waits for a provider.
            return;
        }
        let mut outcome = Outcome::of(result).free_again(self.free_again_ms);
        if !result.ok && result.stop_reason == CANCELLED {
            let stop = self.messages.saved_stop(self.id).await;
            if stop.is_none() && self.messages.shutdown.is_cancelled() {
                self.settled = true;
                return;
            }
            let (state, reason) = stop.unwrap_or((SessionMessageState::Cancelled, BY_OCEAN));
            outcome = Outcome::with_result(result, state, Some(reason), Some(reason.into()));
        }
        self.settle(outcome).await;
    }

    /// Admission refused before the session file recorded the turn: a new row
    /// goes away, and one that was there ends. False when that is not saved, so
    /// the next daemon could still take the turn for one to run.
    pub(crate) async fn refuse(&mut self) -> bool {
        self.settle(self.refusal.clone()).await
    }

    async fn settle(&mut self, outcome: Outcome) -> bool {
        self.settled = true;
        self.messages.settle(self.id, outcome).await
    }
}

impl Drop for RunningMessage {
    fn drop(&mut self) {
        if self.settled {
            self.messages.release(self.id);
            return;
        }
        // Nobody settled the row, such as when admission panicked. The session
        // file may have recorded the turn, so the id is spent and the turn failed.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let (messages, id) = (Arc::clone(&self.messages), self.id);
            let turn = turn_failure(id.0, SessionId::default(), "interrupted");
            handle.spawn(async move { messages.end(id, Outcome::of(&turn)).await });
        }
    }
}

pub(crate) type ReadError = (StatusCode, Json<Value>);

pub(crate) fn read_error(status: StatusCode, error: &str) -> ReadError {
    (status, Json(json!({ "ok": false, "error": error })))
}

fn invalid_query(error: QueryRejection) -> ReadError {
    let error = format!("invalid query parameters: {error}");
    read_error(StatusCode::BAD_REQUEST, &error)
}

pub(crate) fn lookup_failed(error: &anyhow::Error) -> ReadError {
    tracing::warn!(%error, "could not read messages");
    read_error(StatusCode::SERVICE_UNAVAILABLE, LOOKUP_FAILED)
}

/// A row as a list shows it. Why it waited is past once a wake goes on with it, but the row
/// keeps that for the case that the wake comes to nothing.
fn listed(row: &SessionMessage) -> Value {
    let runs = row.state == SessionMessageState::Running;
    json!({
        "id": row.id,
        "kind": row.kind,
        "from_label": row.from_label,
        "session_id": row.to_session,
        "state": row.state.as_str(),
        "reason": row.reason.as_ref().filter(|_| !runs),
        "turn_id": row.turn_id,
        "attempt": row.attempt,
        "created_ms": row.created_ms,
        "started_ms": row.started_ms,
        "finished_ms": row.finished_ms,
        "parent_id": row.parent_id,
        "deadline_ms": row.deadline_ms,
        "not_before_ms": row.not_before_ms,
        "cancel_ms": row.cancel_ms,
    })
}

/// A short value that differs once the state, the turn, its pending permissions or its
/// question do.
fn rev(
    row: &SessionMessage,
    permissions: &[PermissionStatus],
    question: Option<&SessionMessage>,
) -> String {
    let mut parts: Vec<_> = permissions
        .iter()
        .map(|asked| asked.permission_id.to_string())
        .chain(question.map(|question| question.id.to_string()))
        .collect();
    parts.sort();
    parts.push(format!("{} {}", row.state.as_str(), row.turn_id));
    parts.extend(row.not_before_ms.map(|at| at.to_string()));
    let mut rev = format!("{:x}", Sha256::digest(parts.join("\n")));
    rev.truncate(16);
    rev
}

/// The answer to `GET /v1/messages/{id}` as of now.
async fn show(state: &AppState, id: AgentTurnId) -> Result<Value, ReadError> {
    let row = match state.session_messages.lookup(id).await {
        Ok(Some(row)) => row,
        Ok(None) => return Err(read_error(StatusCode::NOT_FOUND, NOT_FOUND)),
        Err(error) => return Err(lookup_failed(&error)),
    };
    let mut pending = Vec::new();
    if row.state == SessionMessageState::Running {
        pending = pending_permissions_snapshot(&state.permissions).await;
        pending.retain(|permission| permission.request_id == row.turn_id);
    }
    let messages = &state.session_messages;
    let question = messages.with_store(move |store| store.open_question(id.0));
    let question = question.await.map_err(|error| lookup_failed(&error))?;
    let mut message = listed(&row);
    message["ok"] = json!(true);
    message["rev"] = json!(rev(&row, &pending, question.as_ref()));
    message["question"] = json!(question.as_ref().map(questions::shown));
    message["permissions"] = json!(pending);
    // A message that waits has only what its last turn said.
    let result = row.result.filter(|_| row.finished_ms.is_some());
    message["result"] = result
        .and_then(|result| serde_json::from_str(&result).ok())
        .unwrap_or_default();
    if !message["result"]["error"].is_null() {
        // The whole message is only in memory, as for `GET /v1/sessions/{id}`.
        let requests = state.requests.read().await;
        let request = requests.get(&row.turn_id);
        if let Some(error) = request.and_then(|request| request.status.error.as_ref()) {
            message["result"]["error"] = json!(error);
        }
    }
    Ok(message)
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct WaitQuery {
    after: Option<String>,
    wait: Option<u64>,
}

/// `GET /v1/messages/{id}`: how a turn is doing, or how it ended. With `after`
/// the answer waits up to `wait` seconds until the message has another `rev`.
pub(crate) async fn get(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<RequestId>,
    query: Result<Query<WaitQuery>, QueryRejection>,
) -> Result<Json<Value>, ReadError> {
    let Query(WaitQuery { after, wait }) = query.map_err(invalid_query)?;
    let after = after.as_deref();
    let wait = wait.unwrap_or(0).min(LONGEST_WAIT_SECS);
    let until = Instant::now() + Duration::from_secs(wait);
    let mut waited = wait == 0;
    loop {
        // Listen before reading, so a change during the read counts as well.
        let changed = state.session_messages.changed.notified();
        let message = show(&state, AgentTurnId(id)).await?;
        if waited || after.is_none_or(|rev| message["rev"] != rev) {
            return Ok(Json(message));
        }
        tokio::select! {
            () = changed => {}
            () = tokio::time::sleep_until(until) => waited = true,
            () = state.shutdown.cancelled() => waited = true,
        }
    }
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct ListQuery {
    session: Option<SessionId>,
    state: Option<String>,
    limit: Option<u32>,
    /// The first message of one chain, which is listed with all beneath it.
    origin: Option<String>,
}

/// `GET /v1/messages`: the newest rows as they are saved, without results.
/// `origin` narrows the list to one whole chain; an unknown one lists nothing.
pub(crate) async fn list(
    State(state): State<AppState>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Value>, ReadError> {
    let Query(query) = query.map_err(invalid_query)?;
    let filter = query.state.as_deref().map(SessionMessageState::parse);
    let filter = filter.transpose().map_err(|_| {
        let error = "invalid state filter: expected queued, running, waiting, done, failed, \
                     cancelled or interrupted";
        read_error(StatusCode::BAD_REQUEST, error)
    })?;
    let origin = query
        .origin
        .as_deref()
        .map(str::parse)
        .transpose()
        .map_err(|_| {
            read_error(
                StatusCode::BAD_REQUEST,
                "invalid origin filter: expected a message id",
            )
        })?;
    let limit = query.limit.unwrap_or(LONGEST_LIST).min(LONGEST_LIST);
    let messages = state.session_messages;
    let rows = messages.with_store(move |store| store.list(query.session, filter, limit, origin));
    let rows = rows.await.map_err(|error| lookup_failed(&error))?;
    let rows: Vec<_> = rows.iter().map(listed).collect();
    Ok(Json(json!({ "ok": true, "messages": rows })))
}

/// `POST /v1/messages/{id}/cancel`: stop a message and all beneath it. Answers
/// with the message as of now, so one that has ended is only shown.
pub(crate) async fn cancel(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<RequestId>,
) -> Result<Json<Value>, ReadError> {
    let id = AgentTurnId(id);
    let cancelled = state.session_messages.cancel(id).await;
    cancelled.map_err(|error| lookup_failed(&error))?;
    show(&state, id).await.map(Json)
}

#[derive(Debug, serde::Deserialize)]
pub(crate) struct CancelSession {
    session_id: SessionId,
}

/// `POST /v1/messages/cancel`: stop all that a session has running or waiting,
/// its jobs too, and all beneath. Answers with the messages that had not been stopped before.
pub(crate) async fn cancel_session(
    State(state): State<AppState>,
    Json(CancelSession { session_id }): Json<CancelSession>,
) -> Result<Json<Value>, ReadError> {
    let which = StopMessages::SessionWithJobs(session_id);
    let stopped = state.session_messages.stop(which).await;
    let stopped = stopped.map_err(|error| lookup_failed(&error))?;
    let stopped: Vec<_> = stopped.iter().map(listed).collect();
    Ok(Json(json!({ "ok": true, "messages": stopped })))
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    mod queue;

    use super::*;
    use crate::{
        agent_turn, agent_turn_admission, app_router, banner_routes,
        cors::BrowserOrigins,
        drain_request_tasks_then_cancel, health,
        host_guard::AllowedHosts,
        register_running_request,
        tests::{
            canonical_test_workspace, fill_lifecycle_bookkeeping, isolated_room_fixture_state,
            process_env_guard_async, write_agent_fixture, TestEnvRestore,
        },
        turn_continuation::{take_up, CONTINUATION_MARKER, TURN_CONTINUED_EXTENSION},
        turn_limiter::{self, TurnLimiter},
        yolo_settings::YoloEnvHere,
        ORPHANED_TURN_ERROR,
    };
    use axum::{response::IntoResponse, routing::post, Router};
    use ocean_agent_sdk::AgentTurnEvent;
    use ocean_core::{PermissionMode, RequestState, SessionToolContext, NOBODY_CAN_APPROVE};
    use std::{future::Future, task::Poll};
    use tokio::task::JoinHandle;
    use tower::ServiceExt;
    use uuid::Uuid;

    const ENV: &[&str] = &[
        "OCEAN_AUTH_FILE",
        "OCEAN_CODEX_AUTH_FILE",
        "OCEAN_CONFIG_DIR",
        "OCEAN_MODEL",
        "OCEAN_YOLO",
        "OCEAN_LONGHOUSE_PREPARE",
        "OCEAN_AGENTS_DIR",
    ];

    struct Fixture {
        state: AppState,
        dir: tempfile::TempDir,
        approvals_on: Option<YoloEnvHere>,
        _env: TestEnvRestore,
        _guard: tokio::sync::MutexGuard<'static, ()>,
    }

    impl Fixture {
        /// The fake runtime with its message rows in a real file.
        async fn new() -> Self {
            let guard = process_env_guard_async().await;
            let env = TestEnvRestore::capture(ENV);
            let dir = tempfile::tempdir().unwrap();
            let mut state = isolated_room_fixture_state(&dir);
            std::env::set_var("OCEAN_LONGHOUSE_PREPARE", "0");
            std::env::set_var("OCEAN_AGENTS_DIR", dir.path().join("agents"));
            let store = SessionMessageStore::open(dir.path().join("m.db")).unwrap();
            state.session_messages = SessionMessages::new(store, None, state.shutdown.clone());
            Self {
                state,
                dir,
                approvals_on: None,
                _env: env,
                _guard: guard,
            }
        }

        /// The next daemon over the same files. The turns of this one stop where
        /// they are, as in a crash. Returns what the next one has to continue.
        async fn restart(&mut self) -> Owed {
            self.state = isolated_room_fixture_state(&self.dir);
            self.turn_approvals_on();
            let runtime = &self.state.runtime;
            runtime.interrupt_unfinished_turns();
            let path = self.dir.path().join("m.db");
            let shutdown = self.state.shutdown.clone();
            let opened = SessionMessages::open(&path, runtime, None, shutdown).await;
            let (messages, owed) = opened.unwrap();
            self.state.session_messages = messages;
            owed
        }

        /// Other tests switch approvals off in the environment at any time.
        fn turn_approvals_on(&mut self) {
            self.approvals_on
                .get_or_insert_with(|| YoloEnvHere::set("0"));
        }

        /// From now on a turn asks to write a file, and waits for the answer.
        fn need_permission(&mut self) {
            std::env::set_var("OCEAN_MODEL", ocean_runtime::FAKE_TOOL_MODEL);
            self.turn_approvals_on();
            let runtime = AgentRuntime::with_config_dir(self.dir.path().to_path_buf());
            self.state.runtime = Arc::new(runtime.unwrap());
        }

        /// Send a turn and return once it waits for its permission.
        async fn start_waiting(&self, body: &Value) -> Value {
            let (status, turn) = self.post(body).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{turn:?}");
            let mut seen = self.message(turn.turn_id.0).await;
            while seen["permissions"] == json!([]) {
                assert_eq!(seen["state"], "running", "{seen}");
                seen = answered(self.wait_after(&seen)).await;
            }
            seen
        }

        /// Ask the daemon to cancel the turn with this id.
        async fn cancel(&self, id: Uuid) -> Value {
            let request = Request::post(format!("/v1/requests/{id}/cancel"));
            let request = request.body(Body::empty()).unwrap();
            let (status, answer) = send(self.state.clone(), request).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
            assert_eq!(answer["request_id"], json!(id));
            answer
        }

        fn body(&self, id: Uuid) -> Value {
            json!({
                "message_id": id,
                "prompt": "ping",
                "cwd": canonical_test_workspace(self.dir.path()),
            })
        }

        /// [`Self::body`] of a turn that a restart may resume.
        fn resumable(&self, id: Uuid) -> Value {
            with(self.body(id), json!({"on_restart": "resume"}))
        }

        async fn post(&self, body: &Value) -> (StatusCode, AgentTurnResponse) {
            post_to(self.state.clone(), body.clone()).await
        }

        fn sql(&self, statement: &str) {
            rusqlite::Connection::open(self.dir.path().join("m.db"))
                .unwrap()
                .execute_batch(statement)
                .unwrap();
        }

        async fn row(&self, id: Uuid) -> Option<SessionMessage> {
            let messages = &self.state.session_messages;
            messages
                .with_store(move |store| store.get(id))
                .await
                .unwrap()
        }

        /// The row once it is final.
        async fn settled_row(&self, id: Uuid) -> SessionMessage {
            wait_for(async || {
                self.row(id)
                    .await
                    .filter(|row| row.state != SessionMessageState::Running)
            })
            .await
        }

        /// The final row once callers see that the turn has ended.
        async fn ended_row(&self, id: Uuid) -> SessionMessage {
            let unfinished = &self.state.session_messages.unfinished;
            wait_for(async || (!lock(unfinished).contains_key(&AgentTurnId(id))).then_some(()))
                .await;
            self.settled_row(id).await
        }

        async fn get(&self, path: &str) -> (StatusCode, Value) {
            get_from(self.state.clone(), path.to_owned()).await
        }

        /// The message as a caller reads it.
        async fn message(&self, id: Uuid) -> Value {
            let (status, message) = self.get(&format!("/v1/messages/{id}")).await;
            assert_eq!(status, StatusCode::OK, "{message}");
            message
        }

        /// Ask for the message again once it is no longer as `seen`.
        fn wait_after(&self, seen: &Value) -> JoinHandle<(StatusCode, Value)> {
            let id = seen["id"].as_str().unwrap();
            let rev = seen["rev"].as_str().unwrap();
            let path = format!("/v1/messages/{id}?after={rev}&wait=55");
            tokio::spawn(get_from(self.state.clone(), path))
        }

        /// [`Self::wait_after`], with the request already being held.
        async fn hold(&self, seen: &Value) -> JoinHandle<(StatusCode, Value)> {
            let held = self.wait_after(seen);
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(!held.is_finished(), "nothing has changed yet");
            held
        }

        /// The claim of a new id.
        async fn claim(&self, body: &Value) -> MessageClaim {
            let request: AgentTurnRequest = serde_json::from_value(body.clone()).unwrap();
            let id = request.message_id.unwrap();
            let (messages, requests) = (&self.state.session_messages, &self.state.requests);
            match messages.claim(id, &request.into(), requests).await {
                Claim::New(claim) => claim,
                Claim::Answered(status, answer) => panic!("{status}: {answer:?}"),
            }
        }

        /// [`Self::body`] as admission hands it to the claim, in a new session.
        fn admitted(&self, session: Uuid) -> PromptRequest {
            let mut request = self.body(Uuid::nil());
            request["session_id"] = json!(session);
            request["create_if_missing"] = json!(true);
            request["client_type"] = json!("test");
            serde_json::from_value(request).unwrap()
        }

        /// The request as this daemon saves it.
        fn saved(&self, request: &Value) -> Value {
            let dir = self.dir.path().canonicalize().unwrap();
            json!({"config_dir": dir, "request": request})
        }

        /// Save the row of a claimed turn, as admission does.
        async fn record(&self, claim: &MessageClaim, admitted: &PromptRequest) -> RunningMessage {
            let running = claim.record(admitted, None, &self.state.runtime).await;
            running.unwrap()
        }

        /// The saved row of a turn that the test ends itself.
        async fn begin(&self, id: Uuid) -> RunningMessage {
            let claim = self.claim(&self.body(id)).await;
            self.record(&claim, &self.admitted(Uuid::new_v4())).await
        }

        /// The saved row of a turn that never got further.
        async fn crash_before_the_session(&self, body: &Value) {
            let claim = self.claim(body).await;
            let admitted = self.admitted(Uuid::new_v4());
            std::mem::forget(self.record(&claim, &admitted).await);
        }

        /// Make the session's file unreadable.
        fn damage(&self, session: Uuid) -> std::path::PathBuf {
            let buckets = std::fs::read_dir(self.dir.path().join("sessions")).unwrap();
            let mut files =
                buckets.map(|bucket| bucket.unwrap().path().join(format!("{session}.json")));
            let file = files.find(|file| file.is_file()).unwrap();
            std::fs::write(&file, "damaged").unwrap();
            file
        }

        /// A session whose newest turn is this one. It ended with this stop
        /// reason, or it is running.
        fn session(&self, turn: Uuid, stop_reason: Option<&str>) -> Uuid {
            let runtime = &self.state.runtime;
            let (session, _, _) = runtime.create_session(".", None).unwrap();
            let lease = runtime.try_session_operation(session).unwrap();
            let recorded = runtime.record_turn_started_with_lease(&lease, turn, "ping");
            recorded.unwrap();
            if let Some(reason) = stop_reason {
                let mut result = turn_failure(turn, session, reason);
                result.ok = matches!(reason, "completed" | "max_turns");
                let recorded = runtime.record_turn_completed_with_lease(&lease, &result);
                recorded.unwrap();
                // No hook hears of what only a test prepares.
                runtime.goes_on_later(&lease);
            }
            session
        }

        fn stores_none_of(&self, texts: &[&str]) {
            let read = |name| std::fs::read(self.dir.path().join(name)).unwrap();
            let raw = [read("m.db"), read("m.db-wal")].concat();
            for text in texts {
                let found = raw.windows(text.len()).any(|part| part == text.as_bytes());
                assert!(!found, "{text} must not be stored");
            }
        }

        fn events(&self, which: impl Fn(&AgentTurnEvent) -> bool) -> usize {
            let (events, _) = self.state.agent_events.subscribe_with_full_replay();
            events.iter().filter(|event| which(&event.event)).count()
        }

        fn turns_started(&self) -> usize {
            self.events(|event| matches!(event, AgentTurnEvent::TurnStarted { .. }))
        }
    }

    /// The request with these fields as well.
    fn with(mut request: Value, fields: Value) -> Value {
        let Value::Object(fields) = fields else {
            panic!("not an object: {fields}");
        };
        request.as_object_mut().unwrap().extend(fields);
        request
    }

    /// The row of a turn that the daemon did not see the end of.
    fn unfinished(id: Uuid, session: Uuid, body: Option<String>) -> SessionMessage {
        let now = Utc::now().timestamp_millis();
        SessionMessage {
            body_hash: "hash".into(),
            from_label: "test".into(),
            state: SessionMessageState::Running,
            started_ms: Some(now),
            body,
            ..SessionMessage::new(id, Some(session), now)
        }
    }

    async fn post_to(state: AppState, body: Value) -> (StatusCode, AgentTurnResponse) {
        let (status, body) = post_raw(state, &body).await;
        (status, serde_json::from_str(&body).expect(&body))
    }

    async fn post_raw(state: AppState, body: &Value) -> (StatusCode, String) {
        let request = Request::post("/")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let app = Router::new().route("/", post(agent_turn)).with_state(state);
        read(app.oneshot(request).await.unwrap()).await
    }

    async fn get_from(state: AppState, path: String) -> (StatusCode, Value) {
        let request = Request::get(path).body(Body::empty()).unwrap();
        send(state, request).await
    }

    /// Through the daemon's whole router, as a caller comes in.
    async fn send(state: AppState, request: Request) -> (StatusCode, Value) {
        let app = app_router(BrowserOrigins::default(), AllowedHosts::default(), true);
        let response = app.with_state(state).oneshot(request).await.unwrap();
        let (status, body) = read(response).await;
        (status, serde_json::from_str(&body).unwrap_or(json!(body)))
    }

    /// The answer to a held request. The limit is far from any normal delay,
    /// but ends before the request would be answered without a change.
    async fn answer(held: JoinHandle<(StatusCode, Value)>) -> (StatusCode, Value) {
        let answer = tokio::time::timeout(Duration::from_secs(45), held).await;
        answer.expect("the held request was not answered").unwrap()
    }

    async fn answered(held: JoinHandle<(StatusCode, Value)>) -> Value {
        let (status, message) = answer(held).await;
        assert_eq!(status, StatusCode::OK, "{message}");
        message
    }

    /// How the runtime reports a turn that ended.
    fn ended(ok: bool, stop_reason: &str, text: &str) -> PromptResponse {
        PromptResponse {
            ok,
            stdout: text.into(),
            ..turn_failure(Uuid::nil(), Uuid::nil(), stop_reason)
        }
    }

    async fn read(response: axum::response::Response) -> (StatusCode, String) {
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    async fn wait_for<T>(probe: impl AsyncFn() -> Option<T>) -> T {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let Some(value) = probe().await {
                    return value;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("condition not reached")
    }

    #[tokio::test]
    async fn a_turn_without_an_id_is_unchanged() {
        let fixture = Fixture::new().await;
        // Even a store that cannot be used does not matter to it.
        fixture.sql("DROP TABLE session_messages");
        let mut body = fixture.body(Uuid::new_v4());
        body.as_object_mut().unwrap().remove("message_id");
        let (status, body) = post_raw(fixture.state.clone(), &body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        for field in ["message_id", "repeated", "on_restart"] {
            assert!(body.get(field).is_none(), "{body}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn ten_simultaneous_posts_of_one_id_start_one_turn() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        let posts: Vec<_> = (0..10)
            .map(|_| tokio::spawn(post_to(fixture.state.clone(), fixture.body(id))))
            .collect();
        let mut answers = Vec::new();
        for answer in posts {
            answers.push(answer.await.unwrap());
        }
        let session = answers[0].1.session_id;
        for (status, answer) in &answers {
            assert!(answer.ok, "{answer:?}");
            assert_eq!(answer.message_id, Some(AgentTurnId(id)));
            assert_eq!(answer.turn_id, AgentTurnId(id));
            assert_eq!(answer.session_id, session);
            assert_eq!(answer.event_id_prefix, id.to_string()[..8]);
            assert_eq!(*status == StatusCode::OK, answer.repeated);
        }
        let first = answers.iter().filter(|(_, answer)| !answer.repeated);
        assert_eq!(first.count(), 1);
        let row = fixture.ended_row(id).await;
        assert_eq!(row.state, SessionMessageState::Done);
        assert_eq!(row.reason, None);
        assert_eq!(row.to_session, Some(session.0));
        assert!(row.finished_ms.is_some());
        assert_eq!(fixture.turns_started(), 1);
        assert_eq!(fixture.state.runtime.list_sessions(None).unwrap().len(), 1);
    }

    /// What the web app sends for a typed message, and sends again byte for byte
    /// after a lost answer.
    #[tokio::test]
    async fn a_message_of_the_web_app_that_comes_twice_starts_one_turn() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        let (session, _, _) = fixture.state.runtime.create_session("/", None).unwrap();
        let message = with(
            fixture.body(id),
            json!({
                "session_id": session,
                "client_type": "surface-web",
                "decision_token": "a secret of the page",
                "client_context": {
                    "client_type": "surface-web",
                    "structural_edit_previews": true,
                },
            }),
        );
        let post = || {
            let request = Request::post("/v1/agent/turns")
                .header("content-type", "application/json")
                .body(Body::from(message.to_string()));
            send(fixture.state.clone(), request.unwrap())
        };
        let (status, first) = post().await;
        assert_eq!(status, StatusCode::ACCEPTED, "{first}");
        let (status, again) = post().await;
        assert_eq!(status, StatusCode::OK, "{again}");
        assert_eq!(again["repeated"], true);
        for answer in [&first, &again] {
            assert_eq!(answer["turn_id"], json!(id));
            assert_eq!(answer["session_id"], json!(session));
        }
        fixture.settled_row(id).await;
        assert_eq!(fixture.turns_started(), 1);
    }

    #[tokio::test]
    async fn a_repeat_is_answered_while_every_turn_slot_is_taken() {
        let mut fixture = Fixture::new().await;
        fixture.state.turn_limiter = TurnLimiter::new(1);
        let (id, other) = (Uuid::new_v4(), Uuid::new_v4());
        let (status, first) = fixture.post(&fixture.body(id)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        // The row is final by the time the turn gives its session up.
        let runtime = &fixture.state.runtime;
        drop(runtime.session_operation(first.session_id.0).await);
        assert_eq!(
            fixture.row(id).await.unwrap().state,
            SessionMessageState::Done
        );
        let limiter = fixture.state.turn_limiter.clone();
        let slot = limiter.acquire_for(true).await.unwrap();

        let (status, repeat) = fixture.post(&fixture.body(id)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(repeat.ok && repeat.repeated);
        assert_eq!(repeat.turn_id, first.turn_id);
        assert_eq!(repeat.session_id, first.session_id);
        assert_eq!(repeat.status, AgentTurnStatus::Completed);

        let (status, refused) = fixture.post(&fixture.body(other)).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(refused.message_id, Some(AgentTurnId(other)));
        assert_eq!(fixture.row(other).await, None);
        drop(slot);
        let (status, retried) = fixture.post(&fixture.body(other)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert!(!retried.repeated);
    }

    #[tokio::test]
    async fn a_repeat_waits_for_the_admission_in_progress() {
        let fixture = Fixture::new().await;
        let id = AgentTurnId::new_v4();
        let request: AgentTurnRequest = serde_json::from_value(fixture.body(id.0)).unwrap();
        let submission = TurnSubmission::from(request);
        let messages = &fixture.state.session_messages;
        let requests = &fixture.state.requests;
        let Claim::New(claim) = messages.claim(id, &submission, requests).await else {
            panic!("a new id is claimed");
        };
        let mut repeat = std::pin::pin!(messages.claim(id, &submission, requests));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), repeat.as_mut())
                .await
                .is_err()
        );
        let session = AgentSessionId::new_v4();
        let admitted = fixture.admitted(session.0);
        let _running = fixture.record(&claim, &admitted).await;
        drop(claim);
        let Claim::Answered(status, answer) = repeat.await else {
            panic!("the repeat is not a second claim");
        };
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer.session_id, session);
        assert_eq!(answer.status, AgentTurnStatus::Running);
        // Another id is never held up, and finished admissions are forgotten.
        let other = AgentTurnId::new_v4();
        let other = messages.claim(other, &submission, requests).await;
        assert!(matches!(other, Claim::New(_)));
        assert_eq!(lock(&messages.admissions).len(), 1);
    }

    #[tokio::test]
    async fn one_id_names_one_request() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        let mut body = fixture.body(id);
        body["decision_token"] = json!("first-token");
        let (status, first) = fixture.post(&body).await;
        assert_eq!(status, StatusCode::ACCEPTED);

        // What may differ between two sendings of one request.
        body["decision_token"] = json!("second-token");
        body["client_context"] = json!({"client_type": "test"});
        body["session_id"] = Value::Null;
        let (status, repeat) = fixture.post(&body).await;
        assert_eq!((status, repeat.repeated), (StatusCode::OK, true));
        fixture.stores_none_of(&["first-token", "second-token"]);

        body["prompt"] = json!("pong");
        let (status, conflict) = fixture.post(&body).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(!conflict.ok && !conflict.repeated);
        assert_eq!(conflict.error.as_deref(), Some(CONFLICT));
        assert_ne!(conflict.session_id, first.session_id);

        // The id of a turn that was sent without one is taken as well.
        let mut plain = fixture.body(id);
        plain.as_object_mut().unwrap().remove("message_id");
        let (_, plain_turn) = fixture.post(&plain).await;
        let (status, conflict) = fixture.post(&fixture.body(plain_turn.turn_id.0)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(conflict.error.as_deref(), Some(CONFLICT));
        assert_eq!(fixture.turns_started(), 2);
    }

    #[test]
    fn the_hash_ignores_key_order_and_nulls_at_every_depth() {
        let hash = |body: &str| body_hash(body.as_bytes());
        let first = hash(r#"{"prompt":"a","advisor":{"enabled":true,"model":null},"cwd":"/"}"#);
        assert_eq!(first.len(), 64);
        assert_eq!(
            first,
            hash(r#"{ "cwd": "/", "role": null, "advisor": {"enabled": true}, "prompt": "a" }"#)
        );
        assert_ne!(
            first,
            hash(r#"{"prompt":"a","advisor":{"enabled":false},"cwd":"/"}"#)
        );
        // Only the top-level fields are left out of it.
        assert_ne!(
            hash(r#"{"project_command":{"message_id":1}}"#),
            hash(r#"{"project_command":{"message_id":2}}"#)
        );
    }

    #[tokio::test]
    async fn bad_bodies_are_rejected_exactly_like_plain_json() {
        async fn plain(Json(request): Json<AgentTurnRequest>) -> impl IntoResponse {
            Json(request)
        }
        async fn submission(submission: TurnSubmission) -> impl IntoResponse {
            Json(submission.request)
        }
        let app = Router::new()
            .route("/plain", post(plain))
            .route("/submission", post(submission))
            .layer(axum::extract::DefaultBodyLimit::max(200))
            .with_state(Fixture::new().await.state);
        let good = json!({"prompt": "a", "cwd": "/", "message_id": Uuid::nil()}).to_string();
        let large = json!({"prompt": "a".repeat(300), "cwd": "/"}).to_string();
        let json_type = Some("application/json");
        for (content_type, body, expected) in [
            (json_type, good.as_str(), StatusCode::OK),
            (None, &good, StatusCode::UNSUPPORTED_MEDIA_TYPE),
            (
                Some("text/plain"),
                &large,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ),
            (json_type, &large, StatusCode::PAYLOAD_TOO_LARGE),
            (json_type, "", StatusCode::BAD_REQUEST),
            (json_type, "{\"prompt\":", StatusCode::BAD_REQUEST),
            (json_type, "{}", StatusCode::UNPROCESSABLE_ENTITY),
            (
                json_type,
                r#"{"prompt":"a","cwd":"/","message_id":"nope"}"#,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            let mut answers = Vec::new();
            for path in ["/plain", "/submission"] {
                let mut request = Request::post(path);
                if let Some(content_type) = content_type {
                    request = request.header("content-type", content_type);
                }
                let request = request.body(Body::from(body.to_owned())).unwrap();
                answers.push(read(app.clone().oneshot(request).await.unwrap()).await);
            }
            assert_eq!(answers[0].0, expected, "{body}");
            assert_eq!(answers[0], answers[1], "{body}");
        }
    }

    #[tokio::test]
    async fn a_refused_turn_leaves_no_row_and_its_id_works_afterwards() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        let mut body = fixture.body(id);

        body["cwd"] = json!("");
        assert_eq!(fixture.post(&body).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(fixture.row(id).await, None);

        let mut body = fixture.body(id);
        body["agent"] = json!("vanished");
        assert_eq!(fixture.post(&body).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(fixture.row(id).await, None);

        let runtime = &fixture.state.runtime;
        let (session, _, _) = runtime.create_session(".", None).unwrap();
        let mut body = fixture.body(id);
        body["session_id"] = json!(session);
        let lease = runtime.try_session_operation(session).unwrap();
        assert_eq!(fixture.post(&body).await.0, StatusCode::CONFLICT);
        assert_eq!(fixture.row(id).await, None);
        drop(lease);

        // The session file cannot record the turn.
        let sessions = runtime.config_dir().join("sessions");
        std::fs::rename(&sessions, sessions.with_extension("saved")).unwrap();
        std::fs::write(&sessions, b"not a directory").unwrap();
        let (status, refused) = fixture.post(&body).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(refused.message_id, Some(AgentTurnId(id)));
        assert_eq!(fixture.row(id).await, None);
        std::fs::remove_file(&sessions).unwrap();
        std::fs::rename(sessions.with_extension("saved"), &sessions).unwrap();

        let (status, accepted) = fixture.post(&body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{accepted:?}");
        assert!(!accepted.repeated);
        assert_eq!(fixture.ended_row(id).await.state, SessionMessageState::Done);
        assert_eq!(fixture.turns_started(), 1);
    }

    #[tokio::test]
    async fn a_turn_without_lifecycle_bookkeeping_settles_its_row() {
        let fixture = Fixture::new().await;
        let _held = fill_lifecycle_bookkeeping(&fixture.state);
        let id = Uuid::new_v4();
        let (status, first) = fixture.post(&fixture.body(id)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{first:?}");
        let row = fixture.ended_row(id).await;
        assert_eq!((row.state, row.reason), (SessionMessageState::Done, None));

        let (status, repeat) = fixture.post(&fixture.body(id)).await;
        assert_eq!((status, repeat.repeated), (StatusCode::OK, true));
        assert_eq!(repeat.session_id, first.session_id);
        assert_eq!(repeat.status, AgentTurnStatus::Completed);
        assert_eq!(fixture.turns_started(), 1);
    }

    #[tokio::test]
    async fn a_row_that_cannot_be_saved_refuses_the_turn() {
        let fixture = Fixture::new().await;
        fixture.sql(
            "CREATE TRIGGER block BEFORE INSERT ON session_messages
             BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
        );
        let id = Uuid::new_v4();
        let (status, refused) = fixture.post(&fixture.body(id)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(refused.error.as_deref(), Some(NOT_SAVED));
        assert!(fixture.state.requests.read().await.is_empty());
        assert!(fixture
            .state
            .runtime
            .list_sessions(None)
            .unwrap()
            .is_empty());

        fixture.sql("DROP TRIGGER block;");
        assert_eq!(
            fixture.post(&fixture.body(id)).await.0,
            StatusCode::ACCEPTED
        );
    }

    #[tokio::test]
    async fn an_id_that_cannot_be_looked_up_is_not_called_unsaved() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        let (status, first) = fixture.post(&fixture.body(id)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        fixture.ended_row(id).await;

        // The turn has run, so the answer must not be the one for "nothing ran".
        fixture.sql("ALTER TABLE session_messages RENAME TO away;");
        let (status, unknown) = fixture.post(&fixture.body(id)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(!unknown.ok && !unknown.repeated);
        assert_eq!(unknown.error.as_deref(), Some(LOOKUP_FAILED));

        fixture.sql("ALTER TABLE away RENAME TO session_messages;");
        let (status, repeat) = fixture.post(&fixture.body(id)).await;
        assert_eq!((status, repeat.repeated), (StatusCode::OK, true));
        assert_eq!(repeat.session_id, first.session_id);
        assert_eq!(repeat.status, AgentTurnStatus::Completed);
        assert_eq!(fixture.turns_started(), 1);
    }

    #[tokio::test]
    async fn a_final_write_that_fails_is_kept_and_saved_on_retry() {
        let fixture = Fixture::new().await;
        let messages = &fixture.state.session_messages;
        let health = async || {
            let Json(health) = health(State(fixture.state.clone())).await;
            serde_json::to_value(health).unwrap()
        };
        assert_eq!(health().await["session_messages"], 7);
        assert_eq!(health().await["message_writes_pending"], 0);
        fixture.sql(
            "CREATE TRIGGER block BEFORE UPDATE ON session_messages
             BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
        );
        let id = Uuid::new_v4();
        assert_eq!(
            fixture.post(&fixture.body(id)).await.0,
            StatusCode::ACCEPTED
        );
        // The caller reads the outcome that is not saved yet, with the result.
        let unsaved = wait_for(async || {
            let message = fixture.message(id).await;
            (message["state"] == "done").then_some(message)
        })
        .await;
        assert_eq!(unsaved["result"]["error"], Value::Null, "{unsaved}");
        assert!(unsaved["finished_ms"].is_i64(), "{unsaved}");
        assert_eq!(health().await["message_writes_pending"], 1);
        assert_eq!(
            fixture.row(id).await.unwrap().state,
            SessionMessageState::Running
        );
        // So does a repeat.
        let (_, repeat) = fixture.post(&fixture.body(id)).await;
        assert!(repeat.repeated);
        assert_eq!(repeat.status, AgentTurnStatus::Completed);

        fixture.sql("DROP TRIGGER block;");
        assert_eq!(fixture.ended_row(id).await.state, SessionMessageState::Done);
        wait_for(async || (messages.writes_pending() == 0).then_some(())).await;
        assert_eq!(fixture.message(id).await, unsaved);
    }

    /// The old routes go once nobody calls them any more.
    #[tokio::test]
    async fn health_counts_the_calls_that_start_work_without_a_message() {
        let fixture = Fixture::new().await;
        let calls = async || {
            let (_, health) = get_from(fixture.state.clone(), "/health".into()).await;
            health["legacy_prompt_calls_total"].clone()
        };
        let mut body = fixture.body(Uuid::new_v4());
        fixture.post(&body).await;
        get_from(fixture.state.clone(), "/v1/requests".into()).await;
        assert_eq!(calls().await, 0);
        body.as_object_mut().unwrap().remove("message_id");
        for (path, counted) in [("/v1/prompt", 1), ("/v1/requests", 2)] {
            let request = Request::post(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()));
            let (status, answer) = send(fixture.state.clone(), request.unwrap()).await;
            assert_eq!(status, StatusCode::OK, "{answer}");
            assert_eq!(calls().await, counted, "{path}");
        }
    }

    #[tokio::test]
    async fn a_refusal_whose_row_cannot_be_removed_keeps_the_id_closed_until_it_is() {
        let fixture = Fixture::new().await;
        fixture.sql(
            "CREATE TRIGGER block BEFORE DELETE ON session_messages
             BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
        );
        let sessions = fixture.state.runtime.config_dir().join("sessions");
        let _ = std::fs::remove_dir_all(&sessions);
        std::fs::write(&sessions, b"not a directory").unwrap();
        // While the row is there, the next daemon could take the turn for one
        // that is still to run. So nobody may hear that it never will.
        let id = Uuid::new_v4();
        for _ in 0..2 {
            let (status, refused) = fixture.post(&fixture.resumable(id)).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(refused.error.as_deref(), Some(LOOKUP_FAILED));
            assert!(!refused.ok && !refused.repeated);
        }
        std::fs::remove_file(&sessions).unwrap();

        fixture.sql("DROP TRIGGER block;");
        let messages = &fixture.state.session_messages;
        wait_for(async || (messages.writes_pending() == 0).then_some(())).await;
        let (status, _) = fixture.post(&fixture.resumable(id)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn a_refused_turn_is_never_called_running_while_its_row_goes_away() {
        let fixture = Fixture::new().await;
        fixture.sql(
            "CREATE TRIGGER block BEFORE DELETE ON session_messages
             BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
        );
        let id = AgentTurnId::new_v4();
        let request: AgentTurnRequest = serde_json::from_value(fixture.body(id.0)).unwrap();
        let submission = TurnSubmission::from(request);
        let messages = &fixture.state.session_messages;
        let requests = &fixture.state.requests;
        let Claim::New(claim) = messages.claim(id, &submission, requests).await else {
            panic!("a new id is claimed");
        };
        let admitted = fixture.admitted(Uuid::new_v4());
        let mut running = fixture.record(&claim, &admitted).await;
        let seen = fixture.message(id.0).await;
        let held = fixture.hold(&seen).await;
        assert!(!running.refuse().await);
        drop((running, claim));
        assert_eq!(messages.writes_pending(), 1);
        assert_eq!(answer(held).await.0, StatusCode::SERVICE_UNAVAILABLE);

        // The repeat has begun its lookup when the retry removes the row.
        let mut repeat = std::pin::pin!(messages.claim(id, &submission, requests));
        let begun = std::future::poll_fn(|context| Poll::Ready(repeat.as_mut().poll(context)));
        let begun = begun.await;
        fixture.sql("DROP TRIGGER block;");
        wait_for(async || (messages.writes_pending() == 0).then_some(())).await;
        let answer = match begun {
            Poll::Ready(answer) => answer,
            Poll::Pending => repeat.await,
        };
        if let Claim::Answered(status, answer) = answer {
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert!(!answer.ok && !answer.repeated);
            assert_eq!(answer.error.as_deref(), Some(LOOKUP_FAILED));
        }
    }

    #[tokio::test]
    async fn a_row_nobody_settles_is_failed() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        let claim = fixture.claim(&fixture.body(id)).await;
        let admitted = fixture.admitted(Uuid::new_v4());
        let runtime = Arc::clone(&fixture.state.runtime);
        let admission = tokio::spawn(async move {
            let _running = claim.record(&admitted, None, &runtime).await.unwrap();
            panic!("fixture: admission unwinds");
        });
        assert!(admission.await.unwrap_err().is_panic());
        let row = fixture.ended_row(id).await;
        assert_eq!(row.state, SessionMessageState::Failed);
        assert_eq!(row.reason.as_deref(), Some("interrupted"));
        let result = &fixture.message(id).await["result"];
        assert_eq!(result["error"], "interrupted", "{result}");
        let (_, repeat) = fixture.post(&fixture.body(id)).await;
        assert!(repeat.repeated);
        assert_eq!(repeat.status, AgentTurnStatus::Failed);
    }

    /// Admit on this task, so the turn task has not run when this returns.
    async fn admit_unpolled(fixture: &Fixture, body: Value) {
        let state = fixture.state.clone();
        let claim = fixture.claim(&body).await;
        let request = serde_json::from_value(body).unwrap();
        let slot = state.turn_limiter.clone().try_acquire_owned().unwrap();
        let (status, _) = agent_turn_admission(state, request, slot, None, Some(claim), None).await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn an_abandoned_turn_is_failed() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        admit_unpolled(&fixture, fixture.body(id)).await;
        let handle = fixture
            .state
            .requests
            .write()
            .await
            .get_mut(&id)
            .and_then(|control| control.handle.take())
            .unwrap();
        handle.abort();
        assert!(handle.await.unwrap_err().is_cancelled());
        let row = fixture.ended_row(id).await;
        assert_eq!(row.state, SessionMessageState::Failed);
        assert_eq!(row.reason.as_deref(), Some("interrupted"));
        // The request list has the words for it, maybe a moment later.
        wait_for(async || {
            let message = fixture.message(id).await;
            (message["result"]["error"] == ORPHANED_TURN_ERROR).then_some(())
        })
        .await;
    }

    #[tokio::test]
    async fn a_turn_is_cancelled_by_whoever_saved_that_first() {
        for (saved, shutting_down, reason) in [
            (true, false, CANCELLED),
            (true, true, CANCELLED),
            (false, false, BY_OCEAN),
        ] {
            let mut fixture = Fixture::new().await;
            fixture.need_permission();
            let id = Uuid::new_v4();
            fixture.start_waiting(&fixture.body(id)).await;
            if shutting_down {
                fixture.state.shutdown.cancel();
            }
            if !saved {
                fixture.sql(
                    "CREATE TRIGGER block BEFORE UPDATE OF cancel_ms ON session_messages
                     BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
                );
            }
            let answer = fixture.cancel(id).await;
            assert_eq!(
                (&answer["ok"], &answer["state"]),
                (&json!(true), &json!("cancelling"))
            );
            let row = fixture.ended_row(id).await;
            assert_eq!(row.state, SessionMessageState::Cancelled);
            assert_eq!(row.reason.as_deref(), Some(reason));
            assert_eq!(row.cancel_ms.is_some(), saved);

            let (_, repeat) = fixture.post(&fixture.body(id)).await;
            assert!(repeat.repeated);
            assert_eq!(repeat.status, AgentTurnStatus::Cancelled);
            wait_for(async || (fixture.cancel(id).await["ok"] == false).then_some(())).await;
            assert_eq!(fixture.row(id).await, Some(row));
        }
    }

    #[tokio::test]
    async fn a_cancel_waits_until_the_turn_is_admitted() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        let claim = fixture.claim(&fixture.body(id)).await;
        let mut admitted = fixture.admitted(Uuid::new_v4());
        let running = fixture.record(&claim, &admitted).await;
        let requests = &fixture.state.requests;
        let mut cancel = std::pin::pin!(fixture.state.session_messages.stop_turn(id, None));
        let early = tokio::time::timeout(Duration::from_millis(100), cancel.as_mut()).await;
        assert!(early.is_err(), "the turn cannot be told yet");

        admitted.request_id = Some(id);
        register_running_request(requests, &mut admitted, "", RequestState::Running).await;
        drop(claim);
        assert_eq!(cancel.await, Some(id));
        let row = fixture.row(id).await.unwrap();
        assert_eq!(row.state, SessionMessageState::Running);
        assert!(row.cancel_ms.is_some());
        drop(running);
    }

    #[tokio::test]
    async fn a_turn_without_an_id_is_cancelled_while_the_table_is_busy() {
        let mut fixture = Fixture::new().await;
        fixture.need_permission();
        let body = with(fixture.body(Uuid::nil()), json!({"message_id": null}));
        let (status, turn) = fixture.post(&body).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let writer = rusqlite::Connection::open(fixture.dir.path().join("m.db")).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        // Less than a write to the table would wait for the other writer.
        let cancel = fixture.cancel(turn.turn_id.0);
        let answer = tokio::time::timeout(Duration::from_secs(3), cancel).await;
        let answer = answer.expect("the turn runs on until the table is free");
        assert_eq!(answer["state"], "cancelling", "{answer}");
    }

    #[tokio::test]
    async fn a_finished_turn_is_read_with_its_result_also_after_a_restart() {
        let mut fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        let (status, turn) = fixture.post(&fixture.body(id)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        fixture.ended_row(id).await;

        let message = fixture.message(id).await;
        let session = turn.session_id.0;
        for (field, expected) in [
            ("ok", json!(true)),
            ("id", json!(id)),
            ("state", json!("done")),
            ("reason", Value::Null),
            ("attempt", json!(1)),
            ("session_id", json!(session)),
            ("turn_id", json!(id)),
            ("question", Value::Null),
            ("permissions", json!([])),
        ] {
            assert_eq!(message.get(field), Some(&expected), "{field}: {message}");
        }
        let detail = fixture.state.runtime.session_detail(session).unwrap();
        let reply = detail.messages.last().unwrap().to_string();
        let result = &message["result"];
        let text = result["text"].as_str().unwrap();
        assert!(!text.is_empty() && reply.contains(text.trim()), "{message}");
        assert_eq!(result["error"], Value::Null);
        assert_eq!(result["truncated"], false);
        assert_eq!(result["model_rounds"], json!(detail.last_turn_model_rounds));
        assert!(result["stop_reason"].is_string() && result["wall_ms"].is_u64());
        assert!(result["usage"]["total_tokens"].is_u64(), "{message}");
        assert!(message.get("body_hash").is_none());

        let owed = fixture.restart().await;
        assert!(owed.messages.is_empty() && owed.continuations.is_empty());
        assert_eq!(fixture.message(id).await, message);
    }

    #[test]
    fn a_message_that_runs_again_does_not_say_why_it_waited() {
        let reason = |state| {
            let row = SessionMessage {
                state,
                reason: Some(SessionMessage::REPLACED.into()),
                ..SessionMessage::new(Uuid::nil(), None, 0)
            };
            listed(&row)["reason"].clone()
        };
        let waits = json!(SessionMessage::REPLACED);
        assert_eq!(reason(SessionMessageState::Waiting), waits);
        assert_eq!(reason(SessionMessageState::Running), Value::Null);
    }

    #[tokio::test]
    async fn a_result_keeps_the_runtimes_verdict_but_not_a_providers_words() {
        let fixture = Fixture::new().await;
        let rejected = PromptResponse {
            code: Some(429),
            terminal_error: Some("provider returned an error (status 429): private".into()),
            ..ended(false, "provider_rejected", "half an ans")
        };
        for (turn, state, reason, error) in [
            (ended(true, "completed", "all"), "done", None, None),
            (ended(true, "max_turns", "summary"), "done", None, None),
            (ended(true, "repeat", "summary"), "done", None, None),
            (
                rejected,
                "failed",
                Some("provider_rejected"),
                Some("provider returned an error (status 429)"),
            ),
            (
                ended(false, "cancelled", "half"),
                "cancelled",
                Some(BY_OCEAN),
                None,
            ),
        ] {
            let id = Uuid::new_v4();
            fixture.begin(id).await.finish(&turn).await;
            let message = fixture.message(id).await;
            assert_eq!(message["state"], state, "{message}");
            assert_eq!(message["reason"], json!(reason), "{message}");
            let result = &message["result"];
            assert_eq!(result["error"], json!(error), "{message}");
            assert_eq!(result["stop_reason"], turn.stop_reason, "{message}");
            assert_eq!(result["text"], turn.stdout, "{message}");
        }
    }

    #[tokio::test]
    async fn a_long_text_keeps_its_end_and_is_marked() {
        let fixture = Fixture::new().await;
        let limit = 32 * 1024;
        for (text, kept) in [
            ("a".repeat(limit), limit),
            (format!("b{}", "a".repeat(limit)), limit),
            // Two bytes each, so the limit falls inside a character.
            (format!("{}.", "é".repeat(limit)), limit - 1),
        ] {
            let id = Uuid::new_v4();
            let turn = ended(true, "completed", &text);
            fixture.begin(id).await.finish(&turn).await;
            let result = &fixture.message(id).await["result"];
            assert_eq!(result["text"], text[text.len() - kept..]);
            assert_eq!(result["truncated"], kept < text.len());
        }
    }

    #[tokio::test]
    async fn a_held_request_is_answered_when_the_turn_ends() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        let mut running = fixture.begin(id).await;
        let seen = fixture.message(id).await;
        assert_eq!(seen["state"], "running", "{seen}");
        assert_eq!(seen["result"], Value::Null, "{seen}");
        // Without a wait, and for a caller that is behind, there is no holding.
        for query in [
            format!("?after={}", seen["rev"].as_str().unwrap()),
            "?wait=55".into(),
            "?after=older&wait=55".into(),
        ] {
            let (_, again) = fixture.get(&format!("/v1/messages/{id}{query}")).await;
            assert_eq!(again, seen, "{query}");
        }

        let held = fixture.hold(&seen).await;
        running.finish(&ended(true, "completed", "answer")).await;
        drop(running);
        let message = answered(held).await;
        assert_eq!(message["state"], "done", "{message}");
        assert_eq!(message["result"]["text"], "answer", "{message}");
        assert_ne!(message["rev"], seen["rev"]);
        assert_eq!(fixture.message(id).await, message);
    }

    #[tokio::test]
    async fn a_turn_runs_for_its_callers_until_its_session_is_free() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        admit_unpolled(&fixture, fixture.body(id)).await;
        // Without the request list the turn can save its row, but not finish.
        let requests = fixture.state.requests.read().await;
        let seen = fixture.message(id).await;
        let held = fixture.hold(&seen).await;
        let session = fixture.settled_row(id).await.to_session.unwrap();
        let runtime = &fixture.state.runtime;
        assert!(runtime.try_session_operation(session).is_err());
        // Any other turn that ends or asks something wakes every held request.
        fixture.state.session_messages.changed.notify_waiters();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!held.is_finished(), "the turn still has its session");
        let again = fixture.message(id).await;
        assert_eq!((&again["state"], &again), (&json!("running"), &seen));
        let (_, repeat) = fixture.post(&fixture.body(id)).await;
        assert_eq!(repeat.status, AgentTurnStatus::Running);

        drop(requests);
        assert_eq!(answered(held).await["state"], "done");
        assert!(runtime.try_session_operation(session).is_ok());
    }

    #[tokio::test]
    async fn a_held_request_is_answered_when_the_turn_needs_a_permission() {
        let mut fixture = Fixture::new().await;
        fixture.need_permission();
        let id = Uuid::new_v4();
        let mut body = fixture.body(id);
        body["decision_token"] = json!("fixture-token");
        admit_unpolled(&fixture, body).await;
        // Without the request list the turn cannot ask yet.
        let requests = fixture.state.requests.read().await;
        let before = fixture.message(id).await;
        assert_eq!(before["permissions"], json!([]), "{before}");
        let held = fixture.hold(&before).await;
        drop(requests);
        let seen = answered(held).await;
        assert_eq!(seen["state"], "running", "{seen}");
        let (_, pending) = fixture.get("/v1/permissions").await;
        assert_eq!(seen["permissions"], pending["permissions"]);
        assert_eq!(seen["permissions"].as_array().unwrap().len(), 1);

        // A caller that cannot decide is held again instead of spinning.
        let held = fixture.hold(&seen).await;
        let permission = seen["permissions"][0]["permission_id"].as_str().unwrap();
        let decision = json!({
            "permission_id": permission,
            "decision": "deny",
            "decision_token": "fixture-token",
        });
        let request = Request::post(format!("/v1/permissions/{permission}/decision"))
            .header("content-type", "application/json")
            .body(Body::from(decision.to_string()))
            .unwrap();
        let (status, decided) = send(fixture.state.clone(), request).await;
        assert_eq!(status, StatusCode::OK, "{decided}");
        let mut message = answered(held).await;
        assert_eq!(message["permissions"], json!([]), "{message}");
        assert_ne!(message["rev"], seen["rev"]);
        while message["state"] == "running" {
            message = answered(fixture.wait_after(&message)).await;
        }
        assert_eq!(message["state"], "done", "{message}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fifty_held_requests_do_not_block_turns() {
        let fixture = Fixture::new().await;
        let (id, other) = (Uuid::new_v4(), Uuid::new_v4());
        let mut running = fixture.begin(id).await;
        let seen = fixture.message(id).await;
        let held: Vec<_> = (0..50).map(|_| fixture.wait_after(&seen)).collect();
        fixture.hold(&seen).await.abort();

        let (status, _) = fixture.post(&fixture.body(other)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(
            fixture.ended_row(other).await.state,
            SessionMessageState::Done
        );
        assert!(held.iter().all(|held| !held.is_finished()));
        running.finish(&ended(true, "completed", "answer")).await;
        drop(running);
        for held in held {
            assert_eq!(answered(held).await["state"], "done");
        }
    }

    #[tokio::test]
    async fn a_held_request_ends_when_the_daemon_shuts_down() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        let _running = fixture.begin(id).await;
        let seen = fixture.message(id).await;
        let held = fixture.hold(&seen).await;
        fixture.state.shutdown.cancel();
        assert_eq!(answered(held).await, seen);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_is_held_for_the_time_it_asks_and_never_over_55_seconds() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        let _running = fixture.begin(id).await;
        let seen = fixture.message(id).await;
        for (wait, held) in [(5, 5), (55, 55), (3600, 55)] {
            let rev = seen["rev"].as_str().unwrap();
            let started = tokio::time::Instant::now();
            let path = format!("/v1/messages/{id}?after={rev}&wait={wait}");
            let (status, message) = fixture.get(&path).await;
            assert_eq!((status, &message), (StatusCode::OK, &seen));
            assert_eq!(started.elapsed().as_secs(), held);
        }
    }

    #[tokio::test]
    async fn a_message_that_cannot_be_shown_says_why() {
        let fixture = Fixture::new().await;
        let (id, unknown) = (Uuid::new_v4(), Uuid::new_v4());
        fixture
            .begin(id)
            .await
            .finish(&ended(true, "completed", ""))
            .await;
        for query in ["", "?after=any&wait=55"] {
            let (status, body) = fixture.get(&format!("/v1/messages/{unknown}{query}")).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(body, json!({"ok": false, "error": "message_not_found"}));
        }
        for path in [
            format!("/v1/messages/{id}?wait=soon"),
            "/v1/messages?state=lost".into(),
            "/v1/messages?session=lost".into(),
            "/v1/messages?limit=-1".into(),
            "/v1/messages?origin=lost".into(),
        ] {
            let (status, body) = fixture.get(&path).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
            assert_eq!(body["ok"], false, "{path}: {body}");
            assert!(body["error"].is_string(), "{path}: {body}");
        }
        fixture.sql("ALTER TABLE session_messages RENAME TO away;");
        for path in [format!("/v1/messages/{id}"), "/v1/messages".into()] {
            let (status, body) = fixture.get(&path).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(body, json!({"ok": false, "error": LOOKUP_FAILED}));
        }
    }

    #[tokio::test]
    async fn the_list_is_newest_first_and_carries_no_results() {
        let fixture = Fixture::new().await;
        let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        let list = async |query: &str| {
            let (status, body) = fixture.get(&format!("/v1/messages{query}")).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["ok"], true);
            body["messages"].as_array().unwrap().clone()
        };
        let listed = async |query: &str| -> Vec<Value> {
            let messages = list(query).await;
            messages.iter().map(|row| row["id"].clone()).collect()
        };
        assert!(list("").await.is_empty());
        let mut turns = Vec::new();
        for id in ids {
            turns.push(fixture.begin(id).await);
        }
        turns[1].finish(&ended(true, "completed", "answer")).await;

        let [first, second, third] = ids.map(|id| json!(id));
        assert_eq!(
            listed("").await,
            [&third, &second, &first].map(Clone::clone)
        );
        assert_eq!(listed("?state=running").await, [third.clone(), first]);
        assert_eq!(listed("?limit=1").await, [third]);
        let finished = list("?state=done").await;
        assert_eq!(finished.len(), 1);
        for field in ["result", "body_hash", "permissions"] {
            assert!(finished[0].get(field).is_none(), "{field}");
        }
        let session = finished[0]["session_id"].as_str().unwrap();
        assert_eq!(listed(&format!("?session={session}")).await, [second]);
        assert!(listed(&format!("?session={session}&state=failed"))
            .await
            .is_empty());

        fixture.sql(
            "INSERT INTO session_messages
                 (id, origin, body_hash, from_label, state, turn_id, created_ms)
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 250)
             SELECT printf('00000000-0000-4000-8000-%012d', i),
                    printf('00000000-0000-4000-8000-%012d', i), 'hash', 'test', 'done',
                    printf('00000000-0000-4000-8000-%012d', i), i FROM n;",
        );
        for query in ["", "?limit=1000"] {
            assert_eq!(list(query).await.len(), 200, "{query}");
        }
    }

    /// `origin` lists one whole chain, the first message with all beneath it,
    /// and nothing of another chain.
    #[tokio::test]
    async fn the_list_of_one_origin_holds_that_chain_only() {
        let fixture = Fixture::new().await;
        let ids = [
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        ];
        let mut turns = Vec::new();
        for (at, id) in ids.into_iter().enumerate() {
            turns.push(fixture.begin(id).await);
            if at == 2 {
                turns[0].finish(&ended(true, "completed", "")).await;
            }
        }
        let [first, child, other, stray] = ids.map(|id| id.to_string());
        // Two chains: `child` beneath `first`, and `stray` beneath `other`.
        fixture.sql(&format!(
            "UPDATE session_messages SET parent_id = '{first}', origin = '{first}', depth = 1 \
             WHERE id IN ('{first}', '{child}');"
        ));
        fixture.sql(&format!(
            "UPDATE session_messages SET parent_id = '{other}', origin = '{other}', depth = 1 \
             WHERE id IN ('{other}', '{stray}');"
        ));
        let list = async |query: &str| -> (StatusCode, Vec<Value>) {
            let (status, body) = fixture.get(&format!("/v1/messages{query}")).await;
            (
                status,
                body["messages"].as_array().cloned().unwrap_or_default(),
            )
        };
        let chain = format!("?origin={first}");
        let (status, rows) = list(&chain).await;
        assert_eq!(status, StatusCode::OK, "{rows:?}");
        let rows: Vec<_> = rows.iter().map(|row| row["id"].clone()).collect();
        assert_eq!(
            rows,
            [json!(child), json!(first)],
            "newest first, and no stray"
        );
        let (_, rows) = list(&format!("{chain}&state=running")).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            rows[0]["id"],
            json!(child),
            "the state filter combines with origin"
        );
        let (_, rows) = list(&format!("?origin={first}&limit=1")).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["id"], json!(child), "the limit holds for a chain");
        let (status, rows) = list(&format!("?origin={}", Uuid::new_v4())).await;
        assert_eq!(
            (status, rows.len()),
            (StatusCode::OK, 0),
            "an unknown origin is empty"
        );
        for query in ["?origin=not-an-id", "?origin=%20"] {
            let (status, _) = list(query).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{query} is refused");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn old_results_and_rows_are_cleaned_up_at_startup_and_every_day() {
        let fixture = Fixture::new().await;
        let messages = &fixture.state.session_messages;
        let finished = async |days: i64| {
            let id = Uuid::new_v4();
            fixture
                .begin(id)
                .await
                .finish(&ended(true, "completed", ""))
                .await;
            fixture.sql(&format!(
                "UPDATE session_messages SET finished_ms = finished_ms - {days} * 86400000
                 WHERE id = '{id}'"
            ));
            id
        };
        let running = Uuid::new_v4();
        let _running = fixture.begin(running).await;
        let mut clean_up = None;
        for _ in 0..2 {
            let fresh = finished(6).await;
            let (old, oldest) = (finished(8).await, finished(91).await);
            clean_up.get_or_insert_with(|| tokio::spawn(Arc::clone(messages).clean_up_daily()));
            tokio::time::sleep(DAY).await;
            wait_for(async || fixture.row(oldest).await.is_none().then_some(())).await;
            let old = fixture.message(old).await;
            assert_eq!(
                (&old["state"], &old["result"]),
                (&json!("done"), &Value::Null)
            );
            assert!(fixture.message(fresh).await["result"].is_object());
            assert_eq!(fixture.message(running).await["state"], "running");
        }
        fixture.state.shutdown.cancel();
        clean_up.unwrap().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_note_that_nobody_read_goes_with_the_daily_clean_up() {
        let fixture = Fixture::new().await;
        let messages = &fixture.state.session_messages;
        let chat = SessionId::new_v4();
        let now = Utc::now().timestamp_millis();
        let (old, fresh) = (Uuid::new_v4(), Uuid::new_v4());
        for (id, days) in [(old, 8), (fresh, 6)] {
            let row = SessionMessage::new(id, Some(chat), now - days * 24 * 60 * 60 * 1000);
            messages
                .with_store(move |store| store.save_note(&row, chat, "n"))
                .await
                .unwrap();
        }
        let clean_up = tokio::spawn(Arc::clone(messages).clean_up_daily());
        wait_for(async || fixture.row(old).await.is_none().then_some(())).await;
        assert!(fixture.row(fresh).await.is_some());
        fixture.state.shutdown.cancel();
        clean_up.await.unwrap();
    }

    #[tokio::test]
    async fn a_request_is_kept_only_while_a_restart_may_run_it() {
        let mut fixture = Fixture::new().await;
        fixture.need_permission();
        let resume = Uuid::new_v4();
        let settings = json!({
            "prompt": "paint the shed",
            "guidance": ["in green"],
            "client_type": "courier",
            "thinking_level": "high",
            "max_turns": 7,
        });
        let settings = with(settings, json!({"on_restart": "resume"}));
        let private = json!({
            "decision_token": "first-token",
            "client_context": {"client_type": "first-context"},
            "images": [{"mime_type": "image/png", "data": "Zmlyc3QgcGljdHVyZQ=="}],
        });
        let body = with(with(fixture.body(resume), settings.clone()), private);
        let waiting = fixture.start_waiting(&body).await;
        let saved = fixture.row(resume).await.unwrap().body.unwrap();
        let resolved = json!({
            "cwd": body["cwd"],
            "session_id": waiting["session_id"],
            "create_if_missing": true,
            "images": [],
        });
        let saved: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(saved, fixture.saved(&with(settings, resolved)));
        fixture.cancel(resume).await;
        assert_eq!(fixture.ended_row(resume).await.body, None);

        // Neither for a caller that wants no second turn nor for one that does
        // not know that there could be one.
        for on_restart in [json!("stop"), Value::Null] {
            let id = Uuid::new_v4();
            let changed =
                json!({"message_id": id, "prompt": "burn the shed", "on_restart": on_restart});
            fixture.start_waiting(&with(body.clone(), changed)).await;
            assert_eq!(fixture.row(id).await.unwrap().body, None);
        }
        fixture.stores_none_of(&["burn the shed", "first-token", "first-context", "Zmlyc3Q"]);
    }

    #[tokio::test]
    async fn on_restart_needs_an_id_and_is_echoed() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        let body = with(fixture.body(id), json!({"on_restart": "stop"}));
        for expected in [StatusCode::ACCEPTED, StatusCode::OK] {
            let (status, answer) = fixture.post(&body).await;
            assert_eq!(status, expected);
            assert_eq!(answer.on_restart, Some(OnRestart::Stop));
        }
        let body = with(body, json!({"on_restart": "resume"}));
        let (status, conflict) = fixture.post(&body).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(conflict.on_restart, Some(OnRestart::Resume));

        let body = with(body, json!({"message_id": null}));
        let (status, refused) = fixture.post(&body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            refused.error.as_deref(),
            Some("on_restart_requires_message_id")
        );
        assert_eq!(fixture.turns_started(), 1);
    }

    #[tokio::test]
    async fn a_turn_creates_the_session_it_names_only_when_asked() {
        let fixture = Fixture::new().await;
        let runtime = &fixture.state.runtime;
        let session = Uuid::new_v4();
        let named = json!({"session_id": session, "client_type": "courier"});
        let body = with(fixture.body(Uuid::new_v4()), named);
        let (status, _) = fixture.post(&body).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(runtime.session_detail_optional(session).unwrap(), None);

        // The second turn finds the session, and it needs no id of its own.
        let body = with(body, json!({"create_if_missing": true}));
        let plain = with(body.clone(), json!({"message_id": null}));
        for (turns, body) in [(1, &body), (2, &plain)] {
            let (status, turn) = fixture.post(body).await;
            assert_eq!((status, turn.session_id.0), (StatusCode::ACCEPTED, session));
            drop(runtime.session_operation(session).await);
            let detail = runtime.session_detail(session).unwrap();
            assert_eq!(detail.last_turn_status.as_deref(), Some("completed"));
            let sent = detail.transcript.iter().filter(|row| row.role == "user");
            assert_eq!(sent.count(), turns);
        }
        let created = |event: &_| matches!(event, AgentTurnEvent::SessionCreated { .. });
        assert_eq!(fixture.events(created), 1);
        let config = runtime.session_model_config_optional(session).unwrap();
        assert_eq!(config.unwrap().client_type.as_deref(), Some("courier"));

        // A session that cannot be read is not replaced by a new one.
        let file = fixture.damage(session);
        let again = json!({"message_id": Uuid::new_v4()});
        let (status, _) = fixture.post(&with(body, again)).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(std::fs::read(file).unwrap(), b"damaged");
    }

    /// What the next daemon finds in the session of an unfinished row.
    #[derive(Debug, Clone, Copy)]
    enum Found {
        NoSession,
        DamagedSession,
        NoTurn,
        /// The row's turn, which ended with this stop reason or was running.
        Turn(Option<&'static str>),
        /// The same for a turn that already resumed the row.
        Resumed(Option<&'static str>),
        /// The row's turn was running, and the user's message is saved.
        Accepted,
        /// The row has been given its second turn, but the first is the newest.
        BeforeResumed,
        /// Another turn, which was running.
        Another,
    }

    #[tokio::test]
    async fn startup_decides_about_every_unfinished_turn_by_its_session() {
        use Found::*;
        use SessionMessageState::{Cancelled, Done, Failed, Interrupted};
        let mut fixture = Fixture::new().await;
        let existing = with(fixture.body(Uuid::nil()), json!({"message_id": null}));
        let first = with(existing.clone(), json!({"create_if_missing": true}));
        let pictures = with(first.clone(), json!({"images": []}));
        let [existing, first, pictures] =
            [existing, first, pictures].map(|request| fixture.saved(&request));
        let copied = with(first.clone(), json!({"config_dir": "/elsewhere"}));
        let (none, damaged) = (Value::Null, json!("damaged"));
        let done = Some((Done, None));
        let cancelled = Some((Cancelled, Some(CANCELLED)));
        let restarted = Some((Interrupted, Some(DAEMON_RESTARTED)));
        let unknown = Some((Interrupted, Some(UNKNOWN_OUTCOME)));
        // With the saved request, whether a caller cancelled the turn, and how
        // the row ends. `None` when the turn is resumed.
        let cases = [
            // The turn ended, and only its row does not tell.
            (Turn(Some("completed")), &existing, false, done),
            (Turn(Some("completed")), &existing, true, done),
            (Turn(Some("max_turns")), &none, false, done),
            (Resumed(Some("completed")), &none, false, done),
            (
                Turn(Some("error")),
                &existing,
                false,
                Some((Failed, Some("error"))),
            ),
            (
                Turn(Some("provider_rejected")),
                &none,
                false,
                Some((Failed, Some("provider_rejected"))),
            ),
            (
                Turn(Some("interrupted")),
                &existing,
                false,
                Some((Failed, Some("interrupted"))),
            ),
            // The daemon died, or it cancelled the turn as it shut down.
            (Turn(None), &existing, false, None),
            (Turn(Some("cancelled")), &existing, false, None),
            (Turn(None), &none, false, restarted),
            (Turn(Some("cancelled")), &none, false, restarted),
            (Resumed(None), &none, false, restarted),
            (Resumed(Some("cancelled")), &none, false, restarted),
            (Turn(None), &damaged, false, restarted),
            // A caller had cancelled the turn.
            (Turn(None), &existing, true, cancelled),
            (Turn(Some("cancelled")), &existing, true, cancelled),
            (Turn(None), &none, true, cancelled),
            (NoSession, &first, true, cancelled),
            // Without its session a turn never started, if it was to create it.
            (NoSession, &first, false, None),
            (NoSession, &none, false, restarted),
            (NoSession, &existing, false, unknown),
            // Nothing tells what became of the turn.
            (BeforeResumed, &none, false, unknown),
            (Another, &existing, false, unknown),
            (Another, &existing, true, unknown),
            (NoTurn, &existing, false, unknown),
            (DamagedSession, &existing, false, unknown),
            // The daemon runs on a copy of the database, maybe with the sessions.
            (NoSession, &copied, false, unknown),
            (Turn(None), &copied, false, unknown),
            // The pictures are saved with the user's message and nowhere else.
            (NoSession, &pictures, false, restarted),
            (Turn(None), &pictures, false, restarted),
            (Accepted, &pictures, false, None),
        ];
        let store = SessionMessageStore::open(fixture.dir.path().join("m.db")).unwrap();
        let mut ids = Vec::new();
        for (found, saved, asked, _) in &cases {
            let (id, second) = (Uuid::new_v4(), Uuid::new_v4());
            let runtime = &fixture.state.runtime;
            let session = match found {
                NoSession => Uuid::new_v4(),
                NoTurn => runtime.create_session(".", None).unwrap().0,
                Turn(end) => fixture.session(id, *end),
                Resumed(end) => fixture.session(second, *end),
                Another => fixture.session(Uuid::new_v4(), None),
                DamagedSession | Accepted | BeforeResumed => fixture.session(id, None),
            };
            if matches!(found, DamagedSession) {
                fixture.damage(session);
            }
            if matches!(found, Accepted | Resumed(_)) {
                let mut stored = runtime.session_write_for_test(session);
                let turn = stored.durable_turn.as_mut().unwrap();
                match found {
                    Accepted => turn.accepted_user_boundary = Some(0),
                    _ => turn.origin = Some(ocean_core::TURN_ORIGIN_CONTINUATION.into()),
                }
                runtime.save_session_for_test(stored);
            }
            let body = match saved {
                Value::Null => None,
                Value::Object(_) => {
                    let mut saved = (*saved).clone();
                    saved["request"]["session_id"] = json!(session);
                    Some(saved.to_string())
                }
                damaged => Some(damaged.to_string()),
            };
            let mut row = unfinished(id, session, body);
            row.created_ms += ids.len() as i64;
            row.cancel_ms = asked.then_some(row.created_ms);
            if matches!(found, Resumed(_) | BeforeResumed) {
                (row.turn_id, row.attempt) = (second, 2);
            }
            store.insert(&row).unwrap();
            ids.push(id);
        }

        let owed = fixture.restart().await;
        let resumed = cases.iter().zip(&ids).filter(|(case, _)| case.3.is_none());
        let resumed: Vec<_> = resumed.map(|(_, id)| AgentTurnId(*id)).collect();
        assert_eq!(owed.messages, resumed);
        // A turn with a row is continued by it or not at all. The others have
        // none, and continue as ever.
        assert_eq!(owed.continuations.len(), 2);
        let left = fixture.state.runtime.pending_continuations();
        assert_eq!(left.len(), 2);
        assert!(left.iter().all(|turn| owed.continuations.contains(turn)));
        take_up(fixture.state.clone(), owed).await;
        for ((found, saved, asked, end), id) in cases.iter().zip(ids) {
            let row = fixture.ended_row(id).await;
            let ended = (row.state, row.reason.as_deref());
            assert_eq!(
                ended,
                end.unwrap_or((Done, None)),
                "{found:?} {saved} {asked}"
            );
            assert!(row.finished_ms.is_some() && row.body.is_none());
        }
        assert_eq!(fixture.turns_started(), resumed.len() + 2);
    }

    #[tokio::test]
    async fn a_resumed_turn_keeps_its_settings_and_quotes_its_request() {
        let fixture = Fixture::new().await;
        let runtime = &fixture.state.runtime;
        let id = Uuid::new_v4();
        let session = fixture.session(id, None);
        let settings = json!({
            "session_id": session,
            "cwd": "/work",
            "project_id": Uuid::new_v4(),
            "guidance": ["in green"],
            "client_type": "courier",
            "agent": "painter",
            "require_named_agent": true,
            "exact_model": true,
            "thinking_level": "high",
            "role": "deep",
            "max_turns": 7,
            "advisor": {"enabled": false},
        });
        let sent = json!({"prompt": "paint the shed\nand its door", "create_if_missing": true});
        let sent = with(settings.clone(), sent);
        let resumed = |body: &Value, session| {
            let row = unfinished(id, session, Some(fixture.saved(body).to_string()));
            serde_json::to_value(after_restart(&row, runtime).unwrap().request).unwrap()
        };
        let got_to = |accepted, model: Option<&str>| {
            let mut stored = runtime.session_write_for_test(session);
            let turn = stored.durable_turn.as_mut().unwrap();
            turn.prompt = "paint the shed\nand its door".into();
            turn.accepted_user_boundary = accepted;
            turn.exact_model = model.map(Into::into);
            runtime.save_session_for_test(stored);
        };
        // It never started, so it starts as it was sent.
        assert_eq!(resumed(&sent, Uuid::new_v4()), sent);

        got_to(None, None);
        let whole = continuation_prompt("paint the shed\nand its door", true);
        assert_eq!(
            resumed(&sent, session),
            with(settings.clone(), json!({"prompt": whole}))
        );

        // Its message is saved, with the pictures, and it holds on to its model.
        got_to(Some(1), Some("fake/fake-ok"));
        let excerpt = continuation_prompt("paint the shed", false);
        assert_eq!(
            resumed(&with(sent, json!({"images": []})), session),
            with(
                settings,
                json!({"prompt": excerpt, "model_id": "fake/fake-ok"})
            )
        );
    }

    #[tokio::test]
    async fn a_turn_that_was_cut_off_is_resumed_once_on_its_row() {
        let mut fixture = Fixture::new().await;
        fixture.need_permission();
        let agents = fixture.dir.path().join("agents");
        write_agent_fixture(&agents, "painter", "tools = ['write']", Some("Paint."));
        let id = Uuid::new_v4();
        let settings = json!({
            "prompt": "paint the shed\nand its door",
            "agent": "painter",
            "require_named_agent": true,
            "exact_model": true,
            "guidance": ["in green"],
        });
        let body = with(fixture.resumable(id), settings);
        let first = fixture.start_waiting(&body).await;
        let session: Uuid = serde_json::from_value(first["session_id"].clone()).unwrap();

        let owed = fixture.restart().await;
        assert_eq!(owed.messages, [AgentTurnId(id)]);
        assert!(owed.continuations.is_empty());
        let seen = fixture.message(id).await;
        assert_eq!(
            (&seen["state"], &seen["turn_id"]),
            (&json!("running"), &json!(id))
        );
        let held = fixture.hold(&seen).await;
        // Without the request list the turn gets no further than its row, so
        // nothing but that can wake the caller.
        let requests = fixture.state.requests.read().await;
        let taking_up = tokio::spawn(take_up(fixture.state.clone(), owed));
        let resumed = answered(held).await;
        drop(requests);
        taking_up.await.unwrap();
        assert_eq!(
            (&resumed["state"], &resumed["attempt"]),
            (&json!("running"), &json!(2))
        );
        assert_ne!(resumed["turn_id"], seen["turn_id"], "{resumed}");
        let row = fixture.ended_row(id).await;
        assert_eq!(row.state, SessionMessageState::Done);
        assert_eq!(resumed["turn_id"], json!(row.turn_id));
        assert_eq!(row.to_session, Some(session));

        let detail = fixture.state.runtime.session_detail(session).unwrap();
        let turn = detail.durable_turn.unwrap();
        assert_eq!(turn.request_id, row.turn_id);
        assert_eq!(turn.agent.as_deref(), Some("painter"));
        assert!(turn.agent_strict);
        assert_eq!(turn.exact_model.as_deref(), Some("fake-tool"));
        let sent = detail.transcript.iter().filter(|row| row.role == "user");
        let sent: Vec<_> = sent.map(|row| row.text.as_str()).collect();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent[1].starts_with(CONTINUATION_MARKER), "{}", sent[1]);
        assert!(!sent[1].contains("and its door"), "{}", sent[1]);
        // The transcript hides the guidance that the model gets with each turn.
        let messages = json!(detail.messages).to_string();
        assert_eq!(messages.matches("in green").count(), 2, "{messages}");
        let continued = |event: &_| {
            matches!(event, AgentTurnEvent::Extension { extension, payload, .. }
                if extension == TURN_CONTINUED_EXTENSION
                    && payload["turn_id"] == json!(row.turn_id)
                    && payload["interrupted_request_id"] == json!(id))
        };
        assert_eq!(fixture.events(continued), 1);

        let (status, repeat) = fixture.post(&body).await;
        assert_eq!((status, repeat.repeated), (StatusCode::OK, true));
        assert_eq!(repeat.turn_id.0, row.turn_id);
        assert_eq!(repeat.status, AgentTurnStatus::Completed);
        let owed = fixture.restart().await;
        assert!(owed.messages.is_empty() && owed.continuations.is_empty());
        assert_eq!(fixture.row(id).await, Some(row));
    }

    #[tokio::test]
    async fn a_turn_that_never_started_runs_as_it_was_sent() {
        let mut fixture = Fixture::new().await;
        let (id, old) = (Uuid::new_v4(), Uuid::new_v4());
        for id in [id, old] {
            let body = fixture.resumable(id);
            fixture.crash_before_the_session(&body).await;
        }
        // The session of this one may have been cleaned up since.
        fixture.sql(&format!(
            "UPDATE session_messages SET started_ms = started_ms - 86400000 WHERE id = '{old}'"
        ));
        let owed = fixture.restart().await;
        assert_eq!(owed.messages, [AgentTurnId(id)]);
        let old = fixture.row(old).await.unwrap();
        assert_eq!(old.state, SessionMessageState::Interrupted);
        assert_eq!(old.reason.as_deref(), Some(UNKNOWN_OUTCOME));

        take_up(fixture.state.clone(), owed).await;
        let row = fixture.ended_row(id).await;
        assert_eq!((row.state, row.attempt), (SessionMessageState::Done, 2));
        let session = row.to_session.unwrap();
        let runtime = &fixture.state.runtime;
        let detail = runtime.session_detail(session).unwrap();
        let sent = detail.transcript.iter().filter(|row| row.role == "user");
        assert_eq!(sent.map(|row| &row.text).collect::<Vec<_>>(), ["ping"]);
        let config = runtime.session_model_config_optional(session).unwrap();
        assert_eq!(config.unwrap().client_type.as_deref(), Some("test"));
        let created = |event: &_| matches!(event, AgentTurnEvent::SessionCreated { .. });
        assert_eq!(fixture.events(created), 1);
    }

    #[tokio::test]
    async fn a_turn_that_shutdown_stops_is_left_to_the_next_daemon() {
        for (on_restart, turns, reason) in [
            (json!("resume"), 1, None),
            (json!("stop"), 0, Some(DAEMON_RESTARTED)),
            (Value::Null, 0, Some(DAEMON_RESTARTED)),
        ] {
            let mut fixture = Fixture::new().await;
            fixture.need_permission();
            let id = Uuid::new_v4();
            let body = with(fixture.body(id), json!({"on_restart": on_restart}));
            fixture.start_waiting(&body).await;
            let running = fixture.row(id).await.unwrap();
            assert_eq!(running.state, SessionMessageState::Running);
            fixture.state.shutdown.cancel();
            let requests = &fixture.state.requests;
            let unwind = Duration::from_secs(15);
            drain_request_tasks_then_cancel(requests, Duration::ZERO, unwind).await;
            let session = running.to_session.unwrap();
            assert_eq!(fixture.row(id).await, Some(running));
            let detail = fixture.state.runtime.session_detail(session).unwrap();
            assert_eq!(detail.last_turn_error.as_deref(), Some("cancelled"));

            let owed = fixture.restart().await;
            take_up(fixture.state.clone(), owed).await;
            let row = fixture.ended_row(id).await;
            assert_eq!(row.reason.as_deref(), reason);
            assert_eq!(row.attempt as usize, 1 + turns);
            assert_eq!(fixture.turns_started(), turns);
        }
    }

    #[tokio::test]
    async fn nothing_is_resumed_once_the_daemon_shuts_down() {
        let mut fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        fixture
            .crash_before_the_session(&fixture.resumable(id))
            .await;
        let owed = fixture.restart().await;
        let limiter = fixture.state.turn_limiter.clone();
        let every_slot = limiter.available_permits() as u32;
        let slots = limiter.acquire_many_owned(every_slot).await.unwrap();
        let taking_up = tokio::spawn(take_up(fixture.state.clone(), owed));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!taking_up.is_finished(), "it queues like any turn");
        fixture.state.shutdown.cancel();
        let ended = tokio::time::timeout(Duration::from_secs(15), taking_up).await;
        ended.expect("shutdown ends the wait").unwrap();
        drop(slots);
        assert_eq!(fixture.turns_started(), 0);

        let owed = fixture.restart().await;
        assert_eq!(owed.messages, [AgentTurnId(id)]);
        take_up(fixture.state.clone(), owed).await;
        assert_eq!(fixture.ended_row(id).await.state, SessionMessageState::Done);
    }

    #[tokio::test]
    async fn a_turn_that_cannot_be_resumed_is_interrupted() {
        let blocked = "CREATE TRIGGER block BEFORE UPDATE OF attempt ON session_messages
                       BEGIN SELECT RAISE(ABORT, 'fixture'); END;";
        let away = "ALTER TABLE session_messages RENAME TO away;";
        for (agent, fault) in [(Some("vanished"), ""), (None, blocked), (None, away)] {
            let mut fixture = Fixture::new().await;
            let id = Uuid::new_v4();
            let body = with(fixture.resumable(id), json!({"agent": agent}));
            fixture.crash_before_the_session(&body).await;
            let owed = fixture.restart().await;
            assert_eq!(owed.messages, [AgentTurnId(id)]);
            fixture.sql(fault);
            take_up(fixture.state.clone(), owed).await;
            if fault == away {
                fixture.sql("ALTER TABLE away RENAME TO session_messages;");
            }
            let row = fixture.ended_row(id).await;
            assert_eq!(row.state, SessionMessageState::Interrupted);
            assert_eq!(row.reason.as_deref(), Some(DAEMON_RESTARTED));
            assert_eq!(fixture.turns_started(), 0);
            let sessions = fixture.state.runtime.list_sessions(None).unwrap();
            assert!(sessions.is_empty());
        }
    }

    #[tokio::test]
    async fn a_cut_off_turn_whose_agent_is_gone_is_interrupted_in_its_session_too() {
        let mut fixture = Fixture::new().await;
        fixture.need_permission();
        let agents = fixture.dir.path().join("agents");
        write_agent_fixture(&agents, "painter", "tools = ['write']", None);
        let id = Uuid::new_v4();
        let body = with(fixture.resumable(id), json!({"agent": "painter"}));
        let first = fixture.start_waiting(&body).await;
        let session: Uuid = serde_json::from_value(first["session_id"].clone()).unwrap();
        std::fs::remove_dir_all(&agents).unwrap();

        let owed = fixture.restart().await;
        assert_eq!(owed.messages, [AgentTurnId(id)]);
        take_up(fixture.state.clone(), owed).await;
        let row = fixture.ended_row(id).await;
        assert_eq!(row.state, SessionMessageState::Interrupted);
        assert_eq!(row.reason.as_deref(), Some(DAEMON_RESTARTED));
        let detail = fixture.state.runtime.session_detail(session).unwrap();
        assert_eq!(detail.last_turn_status.as_deref(), Some("interrupted"));
        assert_eq!(detail.last_turn_error.as_deref(), Some(DAEMON_RESTARTED));
        assert_eq!(fixture.turns_started(), 0);
        let (status, again) = fixture
            .post(&with(body, json!({"message_id": Uuid::new_v4()})))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(again.error.unwrap().starts_with("named_agent_unavailable"));
    }

    #[tokio::test]
    async fn a_newer_turn_in_the_session_replaces_the_one_to_resume() {
        let mut fixture = Fixture::new().await;
        fixture.need_permission();
        let (id, newer) = (Uuid::new_v4(), Uuid::new_v4());
        let first = fixture.start_waiting(&fixture.resumable(id)).await;
        let owed = fixture.restart().await;
        assert_eq!(owed.messages, [AgentTurnId(id)]);
        let session = json!({"session_id": first["session_id"], "prompt": "newer"});
        fixture
            .start_waiting(&with(fixture.body(newer), session))
            .await;

        // It does not wait for the newer turn to end.
        let taking_up = take_up(fixture.state.clone(), owed);
        let ended = tokio::time::timeout(Duration::from_secs(15), taking_up).await;
        ended.expect("the newer turn holds the session");
        let row = fixture.row(id).await.unwrap();
        assert_eq!(row.state, SessionMessageState::Interrupted);
        assert_eq!(row.reason.as_deref(), Some(UNKNOWN_OUTCOME));
        assert_eq!(fixture.message(newer).await["state"], "running");
        assert_eq!(fixture.turns_started(), 1);
    }

    #[tokio::test]
    async fn a_turn_that_waits_to_be_resumed_is_cancelled_for_good() {
        let mut fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        fixture
            .crash_before_the_session(&fixture.resumable(id))
            .await;
        let owed = fixture.restart().await;
        assert_eq!(owed.messages, [AgentTurnId(id)]);
        let held = fixture.hold(&fixture.message(id).await).await;
        let answer = fixture.cancel(id).await;
        assert_eq!(
            (&answer["ok"], &answer["state"]),
            (&json!(true), &json!("cancelled"))
        );
        assert_eq!(answered(held).await["state"], "cancelled");
        take_up(fixture.state.clone(), owed).await;
        assert_eq!(fixture.turns_started(), 0);
        let row = fixture.row(id).await.unwrap();
        assert_eq!(row.state, SessionMessageState::Cancelled);
        assert_eq!(row.reason.as_deref(), Some(CANCELLED));
        assert_eq!(fixture.cancel(id).await["ok"], false);
    }

    #[tokio::test]
    async fn a_resumed_turn_goes_by_both_ids_and_never_loses_its_row() {
        use SessionMessageState::{Cancelled, Interrupted};
        for (cancel_by_first, end) in [
            (Some(true), (Cancelled, CANCELLED)),
            (Some(false), (Cancelled, CANCELLED)),
            (None, (Interrupted, DAEMON_RESTARTED)),
        ] {
            let fixture = Fixture::new().await;
            let id = Uuid::new_v4();
            fixture
                .crash_before_the_session(&fixture.resumable(id))
                .await;
            let messages = &fixture.state.session_messages;
            let runtime = &fixture.state.runtime;
            let owed = messages.claim_resume(AgentTurnId(id), runtime).await;
            let (_, claim) = owed.unwrap();
            let mut admitted = fixture.admitted(Uuid::new_v4());
            let mut running = fixture.record(&claim, &admitted).await;
            let turn_id = claim.turn_id().0;
            if let Some(by_first) = cancel_by_first {
                admitted.request_id = Some(turn_id);
                let requests = &fixture.state.requests;
                let state = RequestState::Running;
                let (_, told) = register_running_request(requests, &mut admitted, "", state).await;
                drop(claim);
                let answer = fixture.cancel(if by_first { id } else { turn_id }).await;
                assert_eq!(answer["state"], "cancelling", "{answer}");
                assert!(told.is_cancelled());
                running.finish(&ended(false, "cancelled", "")).await;
            } else {
                running.refuse().await;
            }
            let row = fixture.row(id).await.unwrap();
            assert_eq!((row.state, row.reason.as_deref()), (end.0, Some(end.1)));
            assert_eq!((row.turn_id, row.attempt), (turn_id, 2));
        }
    }

    /// The web app sends an id with everything that a person types.
    #[tokio::test]
    async fn what_a_person_wrote_goes_on_after_a_restart_and_can_still_ask() {
        let mut fixture = Fixture::new().await;
        fixture.need_permission();
        let person = json!({"client_type": "surface-web"});
        let (id, stops) = (Uuid::new_v4(), Uuid::new_v4());
        let body = with(fixture.body(id), person.clone());
        let stopping = with(fixture.body(stops), person);
        let stopping = with(stopping, json!({"on_restart": "stop"}));
        for body in [&body, &stopping] {
            fixture.start_waiting(body).await;
        }
        let owed = fixture.restart().await;
        assert_eq!(owed.messages, [AgentTurnId(id)]);
        assert!(owed.continuations.is_empty());
        let row = fixture.ended_row(stops).await;
        assert_eq!(row.state, SessionMessageState::Interrupted);

        let mode = PermissionMode::Automatic;
        ocean_agent::persist_permission_mode(fixture.dir.path(), mode).unwrap();
        take_up(fixture.state.clone(), owed).await;
        let mut seen = fixture.message(id).await;
        while seen["permissions"] == json!([]) {
            assert_eq!(seen["state"], "running", "{seen}");
            seen = answered(fixture.wait_after(&seen)).await;
        }
        assert_eq!(seen["attempt"], 2);
        assert_eq!(fixture.turns_started(), 1);
        // The page that never got an answer finds the turn that goes on.
        let (_, repeat) = fixture.post(&body).await;
        assert_eq!(repeat.status, AgentTurnStatus::Running);
        assert_eq!(json!(repeat.turn_id), seen["turn_id"]);
    }

    #[tokio::test]
    async fn a_resumed_turn_is_denied_what_needs_an_approval() {
        for mode in [PermissionMode::Automatic, PermissionMode::Manual] {
            let mut fixture = Fixture::new().await;
            fixture.need_permission();
            let id = Uuid::new_v4();
            fixture.start_waiting(&fixture.resumable(id)).await;
            let owed = fixture.restart().await;
            ocean_agent::persist_permission_mode(fixture.dir.path(), mode).unwrap();
            take_up(fixture.state.clone(), owed).await;
            let row = fixture.ended_row(id).await;
            assert_eq!(row.state, SessionMessageState::Done, "{mode:?}");
            assert_eq!(row.attempt, 2);
            let session = row.to_session.unwrap();
            let detail = fixture.state.runtime.session_detail(session).unwrap();
            let steps = detail.tool_context;
            let denied = |step: &SessionToolContext| step.text.contains(NOBODY_CAN_APPROVE);
            assert!(steps.iter().any(denied), "{steps:?}");
        }
    }

    /// The text below a heading of the document.
    fn documented(heading: &str) -> &'static str {
        include_str!("../../../docs/SESSION_MESSAGES.md")
            .split("\n## ")
            .find_map(|section| section.strip_prefix(heading)?.strip_prefix('\n'))
            .unwrap_or_else(|| panic!("no section {heading}"))
    }

    /// The rows of the table below a heading, one string for each cell.
    fn documented_table(heading: &str) -> Vec<Vec<&'static str>> {
        let lines = documented(heading).lines();
        let rows = lines.filter_map(|line| line.strip_prefix('|')?.strip_suffix('|'));
        let cells = |row: &'static str| row.split('|').map(|cell| cell.trim().trim_matches('`'));
        let rows: Vec<Vec<_>> = rows.skip(2).map(|row| cells(row).collect()).collect();
        assert!(!rows.is_empty(), "no table in {heading}");
        rows
    }

    /// The mark in the last cell.
    fn is_built(row: &[&str]) -> bool {
        match *row.last().unwrap() {
            "built" => true,
            "planned" => false,
            _ => panic!("neither built nor planned: {row:?}"),
        }
    }

    /// Nobody should take a plan for something that exists, or build a part and
    /// leave it marked as planned.
    #[test]
    fn the_document_says_what_is_built() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rooms.db");
        SessionMessageStore::open(&path).unwrap();
        let columns: Vec<String> = rusqlite::Connection::open(&path)
            .unwrap()
            .prepare("SELECT name FROM pragma_table_info('session_messages') ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get("name"))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let built = |heading| {
            let rows = documented_table(heading).into_iter();
            rows.filter(|row| is_built(row))
        };
        let mut documented: Vec<_> = built("The record").map(|row| row[0]).collect();
        documented.sort_unstable();
        assert_eq!(documented, columns);

        for row in documented_table("States") {
            let exists = SessionMessageState::parse(row[0]).is_ok();
            assert_eq!(exists, is_built(&row), "{row:?}");
        }

        let routes = banner_routes();
        let calls = documented_table("Calls for programs");
        for row in &calls {
            assert_eq!(routes.contains(&row[0]), is_built(row), "{row:?}");
        }
        for route in routes.iter().filter(|route| route.contains("/v1/messages")) {
            assert!(calls.iter().any(|row| row[0] == *route), "{route}");
        }
        for row in documented_table("Routes still to move") {
            assert!(routes.contains(&row[0]), "{row:?}");
        }

        let documented: Vec<_> = built("Limits")
            .map(|row| (row[0], row[1].to_string()))
            .collect();
        let kib = RESULT_TEXT_LIMIT / 1024;
        let [time, longest] =
            [helpers::TASK_TIME, helpers::LONGEST_TASK_TIME].map(|time| time.as_secs() / 3_600);
        let [first, second, third] = ocean_store::WAKE_AGAIN_AFTER_MINUTES;
        let limits = [
            ("Text in a result", format!("{kib} KiB")),
            ("One held request", format!("{LONGEST_WAIT_SECS} s")),
            ("Messages in one list", LONGEST_LIST.to_string()),
            ("A result is kept", format!("{RESULT_DAYS} days")),
            ("A message is kept", format!("{ROW_DAYS} days")),
            ("Queued messages for one session", MAX_QUEUED.to_string()),
            (
                "Turn slots that only people get, of 24",
                turn_limiter::FOR_PEOPLE.to_string(),
            ),
            ("Depth of a chain", helpers::LIMITS.depth.to_string()),
            ("Open tasks of one sender", helpers::LIMITS.open.to_string()),
            (
                "Tasks and questions in one chain",
                helpers::LIMITS.chain.to_string(),
            ),
            (
                "Text of a task, a question or an answer",
                format!("{} KiB", helpers::TASK_BYTES / 1024),
            ),
            (
                "Time for a task from an agent",
                format!("{time} h, at most {longest} h"),
            ),
            (
                "More tries to wake a session",
                format!("after {first}, {second} and {third} min"),
            ),
            (
                "Results that share a wake",
                format!("{} s apart", ocean_store::WAKE_GATHERS_MS / 1_000),
            ),
            (
                "Wakes in a row without a message from anybody",
                crate::wakes::MOST_IN_A_ROW.to_string(),
            ),
            (
                "Time to answer a question",
                format!("{} h", questions::ANSWER_TIME.as_secs() / 3_600),
            ),
            (
                "Time for a note to be read",
                format!("{} days", ocean_store::session_messages::NOTE_DAYS),
            ),
            (
                "Longest sleep of the dispatcher toward a deadline, start or wake",
                format!("{} s", crate::message_dispatcher::LOOK_EVERY.as_secs()),
            ),
        ];
        assert_eq!(documented, limits);

        for heading in [
            "Tools for agents",
            "What Ocean promises",
            "Who may reach whom",
            "When things go wrong",
        ] {
            for row in documented_table(heading) {
                is_built(&row);
            }
        }
    }

    #[test]
    fn the_documented_query_shows_a_message() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rooms.db");
        let store = SessionMessageStore::open(&path).unwrap();
        let id = Uuid::new_v4();
        store.insert(&unfinished(id, Uuid::new_v4(), None)).unwrap();
        let query = documented("Looking at the table").split('"').nth(1);
        let database = rusqlite::Connection::open(&path).unwrap();
        let shown = database.query_row(query.unwrap(), [], |row| row.get::<_, String>("id"));
        assert_eq!(shown.unwrap(), id.to_string()[..8]);
    }
}
