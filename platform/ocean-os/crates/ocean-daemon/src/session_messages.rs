//! Turns sent with an id of the caller's own (`message_id`).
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
//! - A row a dead daemon left `running` takes its outcome from the session
//!   file before the next daemon accepts requests.
//! - The final state is saved together with the turn's result, so
//!   `GET /v1/messages/{id}` tells how a turn ended, also after a restart. It
//!   can wait for the turn to end or to need a permission. A provider's own
//!   words about a failure are shown while the request list has them and never
//!   saved.
//!
//! A turn without `message_id` never touches any of this.

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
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
    AgentSessionId, AgentTurnId, AgentTurnRequest, AgentTurnResponse, AgentTurnStatus,
};
use ocean_core::{PermissionStatus, PromptResponse, RequestId, SessionDetail, SessionId};
use ocean_store::{RoomStoreError, SessionMessage, SessionMessageState, SessionMessageStore};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::{sync::Notify, time::Instant};
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;

use super::{
    pending_permissions_snapshot, turn_failure, AppState, PermissionWaitHook, RequestRegistry,
};

/// Reported by `/health` as `session_messages`, so a caller can tell whether
/// this daemon honours `message_id` (1) and serves `/v1/messages` (2).
pub(crate) const VERSION: u32 = 2;

/// The id could not be saved, so nothing ran.
const NOT_SAVED: &str = "message_not_saved";
/// The id could not be looked up, so its turn may have run.
const LOOKUP_FAILED: &str = "message_lookup_failed";
const CONFLICT: &str = "message_id_conflict";
const NOT_FOUND: &str = "message_not_found";

/// The most bytes a result keeps of the turn's text. The session has all of it.
const RESULT_TEXT_LIMIT: usize = 32 * 1024;
const LONGEST_WAIT_SECS: u64 = 55;
const LONGEST_LIST: u32 = 200;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const RESULT_DAYS: u32 = 7;
const ROW_DAYS: u32 = 90;

const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(60);

/// The typed turn request plus, when it carries a `message_id`, the hash of
/// the JSON it came from. Rejects exactly what `Json<AgentTurnRequest>` does.
pub(crate) struct TurnSubmission {
    pub(crate) request: AgentTurnRequest,
    body_hash: String,
}

impl TurnSubmission {
    fn new(request: AgentTurnRequest, body: impl FnOnce(&AgentTurnRequest) -> Vec<u8>) -> Self {
        let body_hash = match request.message_id {
            Some(_) => body_hash(&body(&request)),
            None => String::new(),
        };
        Self { request, body_hash }
    }
}

impl From<AgentTurnRequest> for TurnSubmission {
    fn from(request: AgentTurnRequest) -> Self {
        Self::new(request, |request| {
            serde_json::to_vec(request).expect("turn request serializes")
        })
    }
}

impl<S: Send + Sync> FromRequest<S> for TurnSubmission {
    type Rejection = JsonRejection;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        // Keep the chunks as the ordinary extractor reads them, so its checks,
        // their order and its size limit all stay its own.
        let chunks = Arc::new(Mutex::new(Vec::<Bytes>::new()));
        let seen = Arc::clone(&chunks);
        let (parts, body) = request.into_parts();
        let body = Body::from_stream(body.into_data_stream().map(move |chunk| {
            if let Ok(bytes) = &chunk {
                lock(&seen).push(bytes.clone());
            }
            chunk
        }));
        let Json(request) = Json::from_request(Request::from_parts(parts, body), state).await?;
        Ok(Self::new(request, |_| lock(&chunks).concat()))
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
enum Outcome {
    Finished {
        state: SessionMessageState,
        reason: Option<String>,
        /// JSON for the row; `None` when only the session file knows the end.
        result: Option<String>,
        finished_ms: i64,
    },
    /// Admission refused before the turn existed: the row goes away.
    Refused,
}

impl Outcome {
    fn of(result: &PromptResponse) -> Self {
        let state = match (result.ok, result.stop_reason.as_str()) {
            (true, _) => SessionMessageState::Done,
            (false, "cancelled") => SessionMessageState::Cancelled,
            (false, _) => SessionMessageState::Failed,
        };
        Self::Finished {
            state,
            reason: (!result.ok).then(|| result.stop_reason.clone()),
            result: Some(saved_result(result, state)),
            finished_ms: Utc::now().timestamp_millis(),
        }
    }

    /// The outcome the session file shows for a turn whose daemon is gone.
    fn recovered(row: &SessionMessage, session: Option<&SessionDetail>) -> Self {
        let recorded = session.and_then(|session| {
            let turn = session.durable_turn.as_ref()?;
            let finished_ms = turn.finished_ms?;
            (turn.request_id == row.turn_id).then_some((session, finished_ms))
        });
        let Some((session, finished_ms)) = recorded else {
            return Self::Finished {
                state: SessionMessageState::Interrupted,
                reason: Some("daemon_restarted".into()),
                result: None,
                finished_ms: Utc::now().timestamp_millis(),
            };
        };
        let reason = session.last_turn_error.clone();
        let state = match (session.last_turn_status.as_deref(), reason.as_deref()) {
            (Some("interrupted"), _) => SessionMessageState::Interrupted,
            (_, None) => SessionMessageState::Done,
            (_, Some("cancelled")) => SessionMessageState::Cancelled,
            (_, Some(_)) => SessionMessageState::Failed,
        };
        Self::Finished {
            state,
            reason,
            result: None,
            finished_ms,
        }
    }
}

/// What a row keeps of how its turn ended. The stop reason is the runtime's
/// own, so a turn stopped at its round limit is `done` with `max_turns`.
fn saved_result(turn: &PromptResponse, state: SessionMessageState) -> String {
    // The answer comes last, so a long text loses its beginning.
    let text = &turn.stdout;
    let mut start = text.len().saturating_sub(RESULT_TEXT_LIMIT);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    // As in `/v1/requests`, only a failed turn has an error.
    let failed = state == SessionMessageState::Failed;
    json!({
        "text": &text[start..],
        "error": turn.saved_failure().filter(|_| failed),
        "truncated": start > 0,
        "stop_reason": turn.stop_reason,
        "model_rounds": turn.model_rounds,
        "usage": turn.usage,
        "wall_ms": turn.wall_ms,
    })
    .to_string()
}

pub(crate) struct SessionMessages {
    store: Arc<Mutex<SessionMessageStore>>,
    /// One lock per id now being looked up or admitted.
    admissions: Mutex<HashMap<AgentTurnId, Weak<tokio::sync::Mutex<()>>>>,
    /// Outcomes whose row could not be written yet.
    unsaved: Mutex<HashMap<AgentTurnId, Outcome>>,
    /// Wakes the held requests when a turn has ended or its permissions change.
    changed: Notify,
}

impl SessionMessages {
    fn new(store: SessionMessageStore) -> Arc<Self> {
        Arc::new(Self {
            store: Arc::new(Mutex::new(store)),
            admissions: Mutex::default(),
            unsaved: Mutex::default(),
            changed: Notify::new(),
        })
    }

    #[cfg(test)]
    pub(crate) fn in_memory() -> Arc<Self> {
        Self::new(SessionMessageStore::open_in_memory().expect("in-memory session messages"))
    }

    /// Open the store and settle the rows a previous daemon left `running`.
    /// Call after the session files were reconciled and before serving.
    pub(crate) async fn open(path: &Path, runtime: &AgentRuntime) -> anyhow::Result<Arc<Self>> {
        let messages = Self::new(
            SessionMessageStore::open(path)
                .with_context(|| format!("opening session messages in {}", path.display()))?,
        );
        let running = messages
            .with_store(|store| store.running())
            .await
            .context("reading unfinished session messages")?;
        for row in running {
            let session = row.to_session.and_then(|id| {
                runtime.session_detail_optional(id).unwrap_or_else(|error| {
                    tracing::warn!(message_id = %row.id, %error, "session of an unfinished message is unreadable");
                    None
                })
            });
            let outcome = Outcome::recovered(&row, session.as_ref());
            messages.settle(AgentTurnId(row.id), outcome).await;
        }
        Ok(messages)
    }

    /// Outcomes still waiting to be saved, for `/health`.
    pub(crate) fn writes_pending(&self) -> usize {
        lock(&self.unsaved).len()
    }

    async fn with_store<T: Send + 'static>(
        &self,
        work: impl FnOnce(&SessionMessageStore) -> Result<T, RoomStoreError> + Send + 'static,
    ) -> anyhow::Result<T> {
        let store = Arc::clone(&self.store);
        Ok(tokio::task::spawn_blocking(move || work(&lock(&store))).await??)
    }

    async fn write(&self, id: AgentTurnId, outcome: Outcome) -> anyhow::Result<()> {
        self.with_store(move |store| match outcome {
            Outcome::Finished {
                state,
                reason,
                result,
                finished_ms,
            } => store.finish(
                id.0,
                state,
                reason.as_deref(),
                result.as_deref(),
                finished_ms,
            ),
            Outcome::Refused => store.delete(id.0),
        })
        .await
    }

    /// Save how a turn ended. If that fails, keep it in memory and retry until
    /// it is saved, without holding the caller up.
    async fn settle(self: &Arc<Self>, id: AgentTurnId, outcome: Outcome) {
        let Err(error) = self.write(id, outcome.clone()).await else {
            return;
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
    }

    /// For the permission policy of a turn that has a row.
    pub(crate) fn permission_hook(self: &Arc<Self>) -> PermissionWaitHook {
        let messages = Arc::clone(self);
        Arc::new(move |_| messages.changed.notify_waiters())
    }

    /// Clear old results and remove old rows, now and then every day.
    pub(crate) async fn clean_up_daily(self: Arc<Self>, shutdown: CancellationToken) {
        loop {
            let now = Utc::now();
            let before = |days: u32| (now - DAY * days).timestamp_millis();
            let (results, rows) = (before(RESULT_DAYS), before(ROW_DAYS));
            let cleaned = self.with_store(move |store| store.clean_up(results, rows));
            if let Err(error) = cleaned.await {
                tracing::warn!(%error, "could not clean up old messages");
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(DAY) => {}
            }
        }
    }

    /// The row with an outcome that is not saved yet, and whether it is one of
    /// a refused turn that is still to be removed.
    async fn lookup(&self, id: AgentTurnId) -> anyhow::Result<(Option<SessionMessage>, bool)> {
        // Before the row: a retry writes the row first and forgets the outcome
        // after it, so the other order can miss both.
        let unsaved = lock(&self.unsaved).get(&id).cloned();
        let mut row = self.with_store(move |store| store.get(id.0)).await?;
        let refused = matches!(unsaved, Some(Outcome::Refused));
        if let (
            Some(row),
            Some(Outcome::Finished {
                state,
                reason,
                result,
                finished_ms,
            }),
        ) = (&mut row, unsaved)
        {
            (row.state, row.reason, row.result) = (state, reason, result);
            row.finished_ms = Some(finished_ms);
        }
        Ok((row, refused))
    }

    /// Look a message id up. Waits while another request with the same id is
    /// being admitted, so a repeat gets that request's answer.
    pub(crate) async fn claim(
        self: &Arc<Self>,
        id: AgentTurnId,
        submission: &TurnSubmission,
        requests: &RequestRegistry,
    ) -> Claim {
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
        let admission = admission.lock_owned().await;
        let session_id = submission.request.session_id;
        let (row, refused) = match self.lookup(id).await {
            Ok(found) => found,
            Err(error) => {
                tracing::warn!(message_id = %id, %error, "could not look up a message id");
                let status = StatusCode::SERVICE_UNAVAILABLE;
                return Claim::refused(status, id, session_id, LOOKUP_FAILED);
            }
        };
        match row {
            _ if refused => {
                Claim::refused(StatusCode::SERVICE_UNAVAILABLE, id, session_id, NOT_SAVED)
            }
            Some(row) if row.body_hash != submission.body_hash => {
                Claim::refused(StatusCode::CONFLICT, id, session_id, CONFLICT)
            }
            Some(row) => Claim::repeated(&row),
            // The id names a turn that was sent without one.
            None if requests.read().await.contains_key(&id.0) => {
                Claim::refused(StatusCode::CONFLICT, id, session_id, CONFLICT)
            }
            None => Claim::New(MessageClaim {
                messages: Arc::clone(self),
                id,
                body_hash: submission.body_hash.clone(),
                _admission: admission,
            }),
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
        Self::Answered(status, Box::new(refusal(id, session_id, code)))
    }

    /// The first answer again, with the state the turn has reached since.
    fn repeated(row: &SessionMessage) -> Self {
        let id = AgentTurnId(row.id);
        let turn_id = AgentTurnId(row.turn_id);
        let session_id = AgentSessionId(row.to_session.unwrap_or_default());
        let response = AgentTurnResponse {
            ok: true,
            turn_id,
            status: match row.state {
                SessionMessageState::Running => AgentTurnStatus::Running,
                SessionMessageState::Done => AgentTurnStatus::Completed,
                SessionMessageState::Cancelled => AgentTurnStatus::Cancelled,
                SessionMessageState::Failed | SessionMessageState::Interrupted => {
                    AgentTurnStatus::Failed
                }
            },
            error: None,
            repeated: true,
            ..refusal(id, session_id, "")
        };
        Self::Answered(StatusCode::OK, Box::new(response))
    }
}

fn refusal(id: AgentTurnId, session_id: AgentSessionId, error: &str) -> AgentTurnResponse {
    AgentTurnResponse {
        ok: false,
        turn_id: id,
        session_id,
        status: AgentTurnStatus::Failed,
        event_id_prefix: id.to_string()[..8].to_string(),
        error: Some(error.to_owned()),
        output_tokens: None,
        input_tokens: None,
        cache_read_tokens: None,
        tokens_per_second: None,
        context_usage: None,
        wall_ms: None,
        message_id: Some(id),
        repeated: false,
    }
}

/// A new id on its way through admission. Repeats wait until it is dropped.
pub(crate) struct MessageClaim {
    messages: Arc<SessionMessages>,
    id: AgentTurnId,
    body_hash: String,
    _admission: tokio::sync::OwnedMutexGuard<()>,
}

impl MessageClaim {
    /// Write the row. The caller holds the session lease and has not recorded
    /// the turn yet. On an error nothing may run.
    pub(crate) async fn record(
        &self,
        session_id: AgentSessionId,
        client_type: Option<&str>,
    ) -> Result<RunningMessage, &'static str> {
        let now = Utc::now().timestamp_millis();
        let row = SessionMessage {
            id: self.id.0,
            body_hash: self.body_hash.clone(),
            from_label: client_type.unwrap_or("unknown").to_owned(),
            to_session: Some(session_id.0),
            state: SessionMessageState::Running,
            reason: None,
            turn_id: self.id.0,
            attempt: 1,
            created_ms: now,
            started_ms: Some(now),
            finished_ms: None,
            result: None,
        };
        let saved = self
            .messages
            .with_store(move |store| store.insert(&row))
            .await;
        match saved {
            Ok(()) => Ok(RunningMessage {
                messages: Arc::clone(&self.messages),
                id: self.id,
                settled: false,
            }),
            Err(error) => {
                tracing::warn!(message_id = %self.id, %error, "could not save a message; turn refused");
                Err(NOT_SAVED)
            }
        }
    }
}

/// The saved row of a turn that has not ended. Settle it under the session
/// lease, so the next turn cannot replace the session file's record first.
///
/// Drop it after the lease: that wakes the callers who wait for the turn, and
/// they may send the session's next one at once.
pub(crate) struct RunningMessage {
    messages: Arc<SessionMessages>,
    id: AgentTurnId,
    settled: bool,
}

impl RunningMessage {
    pub(crate) async fn finish(&mut self, result: &PromptResponse) {
        self.settle(Outcome::of(result)).await;
    }

    /// Admission refused before the session file recorded the turn.
    pub(crate) async fn refuse(mut self) {
        self.settle(Outcome::Refused).await;
    }

    async fn settle(&mut self, outcome: Outcome) {
        self.settled = true;
        self.messages.settle(self.id, outcome).await;
    }
}

impl Drop for RunningMessage {
    fn drop(&mut self) {
        if self.settled {
            self.messages.changed.notify_waiters();
            return;
        }
        // Nobody settled the row, such as when admission panicked. The session
        // file may have recorded the turn, so the id is spent and the turn failed.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let (messages, id) = (Arc::clone(&self.messages), self.id);
            let turn = turn_failure(id.0, SessionId::default(), "interrupted");
            handle.spawn(async move {
                messages.settle(id, Outcome::of(&turn)).await;
                messages.changed.notify_waiters();
            });
        }
    }
}

type ReadError = (StatusCode, Json<Value>);

fn read_error(status: StatusCode, error: &str) -> ReadError {
    (status, Json(json!({ "ok": false, "error": error })))
}

fn invalid_query(error: QueryRejection) -> ReadError {
    let error = format!("invalid query parameters: {error}");
    read_error(StatusCode::BAD_REQUEST, &error)
}

fn lookup_failed(error: &anyhow::Error) -> ReadError {
    tracing::warn!(%error, "could not read messages");
    read_error(StatusCode::SERVICE_UNAVAILABLE, LOOKUP_FAILED)
}

/// A row as a list shows it.
fn listed(row: &SessionMessage) -> Value {
    json!({
        "id": row.id,
        "from_label": row.from_label,
        "session_id": row.to_session,
        "state": row.state.as_str(),
        "reason": row.reason,
        "turn_id": row.turn_id,
        "attempt": row.attempt,
        "created_ms": row.created_ms,
        "started_ms": row.started_ms,
        "finished_ms": row.finished_ms,
    })
}

/// A short value that differs once the state, the turn or its pending
/// permissions do. The same tool call asked again has the same permission id,
/// so the time it was asked counts too.
fn rev(row: &SessionMessage, permissions: &[PermissionStatus]) -> String {
    let mut parts: Vec<_> = permissions
        .iter()
        .map(|asked| format!("{} {}", asked.permission_id, asked.created_at))
        .collect();
    parts.sort();
    parts.push(format!("{} {}", row.state.as_str(), row.turn_id));
    let mut rev = format!("{:x}", Sha256::digest(parts.join("\n")));
    rev.truncate(16);
    rev
}

/// The answer to `GET /v1/messages/{id}` as of now.
async fn show(state: &AppState, id: AgentTurnId) -> Result<Value, ReadError> {
    let row = match state.session_messages.lookup(id).await {
        Ok((Some(row), false)) => row,
        Ok(_) => return Err(read_error(StatusCode::NOT_FOUND, NOT_FOUND)),
        Err(error) => return Err(lookup_failed(&error)),
    };
    let mut pending = Vec::new();
    if row.state == SessionMessageState::Running {
        pending = pending_permissions_snapshot(&state.permissions).await;
        pending.retain(|permission| permission.request_id == row.turn_id);
    }
    let mut message = listed(&row);
    message["ok"] = json!(true);
    message["rev"] = json!(rev(&row, &pending));
    message["question"] = Value::Null;
    message["permissions"] = json!(pending);
    message["result"] = row
        .result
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
}

/// `GET /v1/messages`: the newest rows as they are saved, without results.
pub(crate) async fn list(
    State(state): State<AppState>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Value>, ReadError> {
    let Query(query) = query.map_err(invalid_query)?;
    let filter = query.state.as_deref().map(SessionMessageState::parse);
    let filter = filter.transpose().map_err(|_| {
        let error =
            "invalid state filter: expected running, done, failed, cancelled or interrupted";
        read_error(StatusCode::BAD_REQUEST, error)
    })?;
    let limit = query.limit.unwrap_or(LONGEST_LIST).min(LONGEST_LIST);
    let messages = state.session_messages;
    let rows = messages.with_store(move |store| store.list(query.session, filter, limit));
    let rows = rows.await.map_err(|error| lookup_failed(&error))?;
    let rows: Vec<_> = rows.iter().map(listed).collect();
    Ok(Json(json!({ "ok": true, "messages": rows })))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agent_turn, agent_turn_admission, app_router,
        cors::BrowserOrigins,
        health,
        host_guard::AllowedHosts,
        tests::{
            canonical_test_workspace, fill_lifecycle_bookkeeping, isolated_room_fixture_state,
            process_env_guard_async, TestEnvRestore,
        },
        ORPHANED_TURN_ERROR,
    };
    use axum::{response::IntoResponse, routing::post, Router};
    use ocean_agent_sdk::AgentTurnEvent;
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
    ];

    struct Fixture {
        state: AppState,
        dir: tempfile::TempDir,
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
            state.session_messages =
                SessionMessages::new(SessionMessageStore::open(dir.path().join("m.db")).unwrap());
            Self {
                state,
                dir,
                _env: env,
                _guard: guard,
            }
        }

        fn body(&self, id: Uuid) -> Value {
            json!({
                "message_id": id,
                "prompt": "ping",
                "cwd": canonical_test_workspace(self.dir.path()),
            })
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

        async fn ended_row(&self, id: Uuid) -> SessionMessage {
            wait_for(async || {
                self.row(id)
                    .await
                    .filter(|row| row.state != SessionMessageState::Running)
            })
            .await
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

        /// The saved row of a turn that the test ends itself.
        async fn begin(&self, id: Uuid) -> RunningMessage {
            let request: AgentTurnRequest = serde_json::from_value(self.body(id)).unwrap();
            let messages = &self.state.session_messages;
            let claim = messages
                .claim(AgentTurnId(id), &request.into(), &self.state.requests)
                .await;
            let Claim::New(claim) = claim else {
                panic!("a new id is claimed");
            };
            let session = AgentSessionId::new_v4();
            claim.record(session, Some("test")).await.unwrap()
        }

        fn turns_started(&self) -> usize {
            let (events, _) = self.state.agent_events.subscribe_with_full_replay();
            events
                .iter()
                .filter(|event| matches!(event.event, AgentTurnEvent::TurnStarted { .. }))
                .count()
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
        assert!(body.get("message_id").is_none() && body.get("repeated").is_none());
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

    #[tokio::test]
    async fn a_repeat_is_answered_while_every_turn_slot_is_taken() {
        let mut fixture = Fixture::new().await;
        fixture.state.turn_limiter = Arc::new(tokio::sync::Semaphore::new(1));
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
        let slot = limiter.acquire_owned().await.unwrap();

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
        let _running = claim.record(session, None).await.unwrap();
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
        let raw = std::fs::read(fixture.dir.path().join("m.db-wal")).unwrap();
        for text in ["first-token", "second-token", "ping"] {
            let found = raw.windows(text.len()).any(|part| part == text.as_bytes());
            assert!(!found, "{text} must not be stored");
        }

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
            .layer(axum::extract::DefaultBodyLimit::max(200));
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
        assert_eq!(health().await["session_messages"], 2);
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
        wait_for(async || (messages.writes_pending() == 1).then_some(())).await;
        assert_eq!(health().await["message_writes_pending"], 1);
        assert_eq!(
            fixture.row(id).await.unwrap().state,
            SessionMessageState::Running
        );
        // A repeat already hears the outcome that is not saved yet.
        let (_, repeat) = fixture.post(&fixture.body(id)).await;
        assert!(repeat.repeated);
        assert_eq!(repeat.status, AgentTurnStatus::Completed);
        // So does a caller that reads the message, with the result.
        let unsaved = fixture.message(id).await;
        assert_eq!(unsaved["state"], "done", "{unsaved}");
        assert_eq!(unsaved["result"]["error"], Value::Null, "{unsaved}");
        assert!(unsaved["finished_ms"].is_i64(), "{unsaved}");

        fixture.sql("DROP TRIGGER block;");
        assert_eq!(fixture.ended_row(id).await.state, SessionMessageState::Done);
        wait_for(async || (messages.writes_pending() == 0).then_some(())).await;
        assert_eq!(fixture.message(id).await, unsaved);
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
        let id = Uuid::new_v4();
        let (status, _) = fixture.post(&fixture.body(id)).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        std::fs::remove_file(&sessions).unwrap();
        let (status, refused) = fixture.post(&fixture.body(id)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(!refused.repeated);

        fixture.sql("DROP TRIGGER block;");
        let messages = &fixture.state.session_messages;
        wait_for(async || (messages.writes_pending() == 0).then_some(())).await;
        assert_eq!(
            fixture.post(&fixture.body(id)).await.0,
            StatusCode::ACCEPTED
        );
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
        let running = claim.record(AgentSessionId::new_v4(), None).await.unwrap();
        let seen = fixture.message(id.0).await;
        let held = fixture.hold(&seen).await;
        running.refuse().await;
        drop(claim);
        assert_eq!(messages.writes_pending(), 1);
        assert_eq!(answer(held).await.0, StatusCode::NOT_FOUND);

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
            assert_eq!(answer.error.as_deref(), Some(NOT_SAVED));
        }
    }

    #[tokio::test]
    async fn a_row_nobody_settles_is_failed() {
        let fixture = Fixture::new().await;
        let id = AgentTurnId::new_v4();
        let request: AgentTurnRequest = serde_json::from_value(fixture.body(id.0)).unwrap();
        let messages = Arc::clone(&fixture.state.session_messages);
        let claim = messages
            .claim(id, &request.into(), &fixture.state.requests)
            .await;
        let Claim::New(claim) = claim else {
            panic!("a new id is claimed");
        };
        let admission = tokio::spawn(async move {
            let _running = claim.record(AgentSessionId::new_v4(), None).await.unwrap();
            panic!("fixture: admission unwinds");
        });
        assert!(admission.await.unwrap_err().is_panic());
        let row = fixture.ended_row(id.0).await;
        assert_eq!(row.state, SessionMessageState::Failed);
        assert_eq!(row.reason.as_deref(), Some("interrupted"));
        let result = &fixture.message(id.0).await["result"];
        assert_eq!(result["error"], "interrupted", "{result}");
        let (_, repeat) = fixture.post(&fixture.body(id.0)).await;
        assert!(repeat.repeated);
        assert_eq!(repeat.status, AgentTurnStatus::Failed);
    }

    /// Admit on this task, so the turn task has not run when this returns.
    async fn admit_unpolled(fixture: &Fixture, id: Uuid) {
        let state = fixture.state.clone();
        let request: AgentTurnRequest = serde_json::from_value(fixture.body(id)).unwrap();
        let submission = TurnSubmission::from(request);
        let claim = state
            .session_messages
            .claim(AgentTurnId(id), &submission, &state.requests)
            .await;
        let Claim::New(claim) = claim else {
            panic!("a new id is claimed");
        };
        let slot = state.turn_limiter.clone().try_acquire_owned().unwrap();
        let (status, _) =
            agent_turn_admission(state, submission.request, slot, None, Some(claim)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn an_abandoned_turn_is_failed() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        admit_unpolled(&fixture, id).await;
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
    async fn a_cancelled_turn_is_cancelled() {
        let fixture = Fixture::new().await;
        let id = AgentTurnId::new_v4();
        let request: AgentTurnRequest = serde_json::from_value(fixture.body(id.0)).unwrap();
        let messages = &fixture.state.session_messages;
        let claim = messages
            .claim(id, &request.into(), &fixture.state.requests)
            .await;
        let Claim::New(claim) = claim else {
            panic!("a new id is claimed");
        };
        let session = AgentSessionId::new_v4();
        let mut running = claim.record(session, Some("test")).await.unwrap();
        running
            .finish(&turn_failure(id.0, session.0, "cancelled"))
            .await;
        drop(claim);
        let row = fixture.row(id.0).await.unwrap();
        assert_eq!(row.state, SessionMessageState::Cancelled);
        assert_eq!(row.from_label, "test");
        let (_, repeat) = fixture.post(&fixture.body(id.0)).await;
        assert!(repeat.repeated);
        assert_eq!(repeat.status, AgentTurnStatus::Cancelled);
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

        let path = fixture.dir.path().join("m.db");
        let runtime = &fixture.state.runtime;
        fixture.state.session_messages = SessionMessages::open(&path, runtime).await.unwrap();
        assert_eq!(fixture.message(id).await, message);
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
                Some("cancelled"),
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
    async fn a_held_request_is_answered_once_the_session_is_free() {
        let fixture = Fixture::new().await;
        let id = Uuid::new_v4();
        admit_unpolled(&fixture, id).await;
        let mut woken = std::pin::pin!(fixture.state.session_messages.changed.notified());
        // Without the request list the turn can save its row, but not finish.
        let requests = fixture.state.requests.read().await;
        let session = fixture.ended_row(id).await.to_session.unwrap();
        let runtime = &fixture.state.runtime;
        assert!(runtime.try_session_operation(session).is_err());
        let early = tokio::time::timeout(Duration::from_millis(200), woken.as_mut()).await;
        assert!(early.is_err(), "the turn still has its session");

        drop(requests);
        let woken = tokio::time::timeout(Duration::from_secs(15), woken).await;
        woken.expect("nobody was told that the turn is over");
        assert!(runtime.try_session_operation(session).is_ok());
    }

    #[tokio::test]
    async fn a_held_request_is_answered_when_the_turn_needs_a_permission() {
        let mut fixture = Fixture::new().await;
        std::env::set_var("OCEAN_MODEL", ocean_runtime::FAKE_TOOL_MODEL);
        std::env::set_var("OCEAN_YOLO", "0");
        let runtime = AgentRuntime::with_config_dir(fixture.dir.path().to_path_buf());
        fixture.state.runtime = Arc::new(runtime.unwrap());
        let id = Uuid::new_v4();
        let mut body = fixture.body(id);
        body["decision_token"] = json!("fixture-token");
        assert_eq!(fixture.post(&body).await.0, StatusCode::ACCEPTED);

        let mut seen = fixture.message(id).await;
        while seen["permissions"] == json!([]) {
            assert_eq!(seen["state"], "running", "{seen}");
            seen = answered(fixture.wait_after(&seen)).await;
        }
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
            "INSERT INTO session_messages (id, body_hash, from_label, state, turn_id, created_ms)
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 250)
             SELECT printf('00000000-0000-4000-8000-%012d', i), 'hash', 'test', 'done',
                    printf('00000000-0000-4000-8000-%012d', i), i FROM n;",
        );
        for query in ["", "?limit=1000"] {
            assert_eq!(list(query).await.len(), 200, "{query}");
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
        let shutdown = fixture.state.shutdown.clone();
        let mut clean_up = None;
        for _ in 0..2 {
            let fresh = finished(6).await;
            let (old, oldest) = (finished(8).await, finished(91).await);
            clean_up.get_or_insert_with(|| {
                tokio::spawn(Arc::clone(messages).clean_up_daily(shutdown.clone()))
            });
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
        shutdown.cancel();
        clean_up.unwrap().await.unwrap();
    }

    #[tokio::test]
    async fn startup_takes_the_outcome_from_the_session_file() {
        let fixture = Fixture::new().await;
        let runtime = &fixture.state.runtime;
        let path = fixture.dir.path().join("m.db");
        let row = |session: Option<Uuid>, turn: Uuid| SessionMessage {
            id: turn,
            body_hash: "hash".into(),
            from_label: "test".into(),
            to_session: session,
            state: SessionMessageState::Running,
            reason: None,
            turn_id: turn,
            attempt: 1,
            created_ms: 1,
            started_ms: Some(1),
            finished_ms: None,
            result: None,
        };
        // Each session's newest recorded turn, and how it ended.
        let recorded = |reason: Option<&str>| {
            let (session, _, _) = runtime.create_session(".", None).unwrap();
            let lease = runtime.try_session_operation(session).unwrap();
            let turn = Uuid::new_v4();
            runtime
                .record_turn_started_with_lease(&lease, turn, "ping")
                .unwrap();
            if let Some(reason) = reason {
                let mut result = turn_failure(turn, session, reason);
                result.ok = matches!(reason, "stop" | "max_turns");
                runtime
                    .record_turn_completed_with_lease(&lease, &result)
                    .unwrap();
            }
            (Some(session), turn)
        };
        use SessionMessageState::{Cancelled, Done, Failed, Interrupted};
        let replaced = (recorded(Some("stop")).0, Uuid::new_v4());
        let cases = [
            (recorded(Some("stop")), Done, None),
            (recorded(Some("max_turns")), Done, None),
            (recorded(Some("error")), Failed, Some("error")),
            (recorded(Some("cancelled")), Cancelled, Some("cancelled")),
            (recorded(None), Interrupted, Some("daemon_restarted")),
            (replaced, Interrupted, Some("daemon_restarted")),
            (
                (Some(Uuid::new_v4()), Uuid::new_v4()),
                Interrupted,
                Some("daemon_restarted"),
            ),
            (
                (None, Uuid::new_v4()),
                Interrupted,
                Some("daemon_restarted"),
            ),
        ];
        let store = SessionMessageStore::open(&path).unwrap();
        for ((session, turn), _, _) in &cases {
            store.insert(&row(*session, *turn)).unwrap();
        }
        drop(store);

        assert!(runtime.interrupt_unfinished_turns().is_empty());
        let messages = SessionMessages::open(&path, runtime).await.unwrap();
        assert_eq!(messages.writes_pending(), 0);
        for ((_, turn), state, reason) in cases {
            let row = fixture.row(turn).await.unwrap();
            assert_eq!((row.state, row.reason.as_deref()), (state, reason));
            assert!(row.finished_ms.is_some());
        }
    }
}
