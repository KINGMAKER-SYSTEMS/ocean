//! `GET /v1/running`: every turn that runs now or waits for a provider, what needs a
//! person, the helpers at work and what chats wait for.
//!
//! It joins what the daemon already knows: the request registry and the open
//! permissions, what was heard of each turn (`AgentRuntime::turn_signs`, which
//! says what silent means), the session index, the resting logins and the
//! messages that no session sent and that failed. Nothing is
//! kept but the ids of the entries that a person has seen.
//!
//! An entry's `text` never has the details of a call. They are in the answers of
//! `GET /v1/permissions`, for whoever may read those, so this answer is the same
//! for everybody. A title holds a person's own words: it goes into the answer
//! and nowhere else, and no type here that holds one implements `Debug`.

#[cfg(test)]
mod tests;

use std::{
    cmp::Reverse,
    collections::HashSet,
    path::{Path, PathBuf},
    time::Duration,
};

use axum::{extract::State, Json};
use chrono::{DateTime, Utc};
use ocean_agent::{AgentRuntime, BadEnding, SessionOverview, TurnEnding, TurnSigns};
use ocean_core::{
    classify_session, PermissionStatus, RequestId, RequestStatus, SessionId, SessionKind,
    SessionSummary,
};
use ocean_observatory::{AttentionItem, AttentionPriority};
use ocean_store::{Job, SessionMessage, SessionMessageState};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{json, Value};
use tokio::task::spawn_blocking;

use crate::provider_auth::{spent_logins, SpentLogin};
use crate::provider_wait::{self, Shown, WaitingChat};
use crate::{
    helpers, jobs, pending_permissions_snapshot, requests_snapshot, room_agent_authority::ApiError,
    AppState,
};

/// A chat that ended badly longer ago does not need anybody any more.
const FORGET_AFTER: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Before the text of an entry whose turn no person began.
const WOKEN: &str = "Ocean woke this chat. ";

/// A turn that runs now, or that waits until a provider can serve it.
#[derive(Serialize)]
struct Running {
    turn: RequestId,
    chat: Option<SessionId>,
    /// The first words of a chat that has no title.
    title: String,
    client: Option<String>,
    kind: SessionKind,
    model: Option<String>,
    folder: Option<String>,
    state: Value,
    started_ms: Option<i64>,
    last_event_ms: Option<i64>,
    /// The tool at work.
    tool: Option<String>,
    /// Ocean started it by itself, for something that the chat waited for. It can wait
    /// for a provider like any other turn.
    wake: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting: Option<Shown>,
}

#[derive(Clone, Copy)]
enum Kind {
    /// A tool waits for a permission, or a form or a choice for its answer.
    Question,
    /// A person's chat stopped before it was done, and nobody stopped it.
    Failed,
    /// Nothing was heard of a turn for a long time.
    Stuck,
    /// A login rests until its plan allows more.
    PlanEmpty,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Failed => "failed",
            Self::Stuck => "stuck",
            Self::PlanEmpty => "plan_empty",
        }
    }
}

impl Serialize for Kind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

/// Something that waits for a person.
#[derive(Serialize)]
struct NeedsYou {
    /// Another turn, question or limit has another id. So what was seen stays
    /// away, and what is new appears.
    id: String,
    kind: Kind,
    chat: Option<SessionId>,
    #[serde(skip)]
    turn: Option<RequestId>,
    /// The tool that waits for a permission.
    #[serde(skip_serializing_if = "Option::is_none")]
    tool: Option<String>,
    /// The message that no session sent and that failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<RequestId>,
    /// The key of the room whose agent asks for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    room: Option<String>,
    title: String,
    folder: Option<String>,
    since_ms: i64,
    text: String,
    /// When it is over by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    until_ms: Option<i64>,
}

/// A task that a chat has given to a helper and that has not ended.
#[derive(Serialize)]
struct Helper {
    /// Its message. `POST /v1/requests/{id}/cancel` stops it, whether a turn runs or not.
    id: RequestId,
    /// The chat that sent it, and the helper's own.
    chat: Option<SessionId>,
    session: Option<SessionId>,
    title: String,
    /// What it does now, in a few words.
    doing: String,
    since_ms: i64,
}

/// What a chat waits for without a turn.
#[derive(Serialize)]
struct Waits {
    /// Its number among the jobs of all chats. `POST /v1/jobs/{n}/stop` ends it.
    job: i64,
    chat: SessionId,
    title: String,
    text: String,
    since_ms: i64,
    until_ms: Value,
}

struct Overview {
    running: Vec<Running>,
    needs_you: Vec<NeedsYou>,
    helpers: Vec<Helper>,
    waits: Vec<Waits>,
}

pub(super) async fn running(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let Overview {
        running,
        needs_you,
        helpers,
        waits,
    } = unseen(&state).await?;
    Ok(Json(json!({
        "ok": true, "running": running, "needs_you": needs_you, "helpers": helpers, "waits": waits,
    })))
}

#[derive(Deserialize)]
pub(super) struct Seen {
    id: String,
}

/// Take one entry off the list. An id that is not on it is no mistake: somebody
/// else was faster.
pub(super) async fn seen(
    State(state): State<AppState>,
    Json(Seen { id }): Json<Seen>,
) -> Result<Json<Value>, ApiError> {
    static CHANGE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _change = CHANGE.lock().await;
    let Overview { needs_you, .. } = overview(&state).await?;
    let file = seen_file(&state.runtime);
    let saved = spawn_blocking(move || {
        let mut seen = seen_ids(&file);
        seen.insert(id);
        // What is over does not come back, so its id can go.
        let ids = needs_you.into_iter().map(|entry| entry.id);
        let kept: Vec<String> = ids.filter(|id| seen.contains(id)).collect();
        ocean_agent::replace_file(&file, json!({ "seen": kept }).to_string())
    });
    match saved.await {
        Ok(Ok(())) => Ok(Json(json!({ "ok": true }))),
        Ok(Err(error)) => {
            tracing::warn!(%error, "what a person has seen was not saved");
            Err(ApiError::internal("seen_not_saved"))
        }
        Err(_) => Err(ApiError::internal("seen_not_saved")),
    }
}

/// The same entries for the Observatory, which takes no words of a chat: ids and
/// fixed codes. A login is no execution, so it is not among them.
pub(super) async fn attention(state: &AppState) -> Vec<AttentionItem> {
    let Ok(Overview { needs_you, .. }) = unseen(state).await else {
        return Vec::new();
    };
    let item = |entry: NeedsYou| {
        let (priority, reason) = match entry.kind {
            Kind::Question => (AttentionPriority::High, "permission_waiting"),
            Kind::Failed => (AttentionPriority::Critical, "execution_error"),
            Kind::Stuck => (AttentionPriority::High, "execution_silent"),
            Kind::PlanEmpty => return None,
        };
        Some(AttentionItem {
            execution_id: entry.turn?.to_string(),
            priority,
            reason: reason.to_owned(),
            occurred_at: DateTime::from_timestamp_millis(entry.since_ms)?.to_rfc3339(),
            dismissed: false,
            interrupted: false,
        })
    };
    needs_you.into_iter().filter_map(item).collect()
}

/// The ids of the questions that nobody has answered or seen.
pub(super) async fn questions(state: &AppState) -> Result<HashSet<String>, ApiError> {
    let needs_you = unseen(state).await?.needs_you.into_iter();
    let questions = needs_you.filter(|entry| matches!(entry.kind, Kind::Question));
    Ok(questions.map(|entry| entry.id).collect())
}

/// What nobody has seen yet, beside what runs.
async fn unseen(state: &AppState) -> Result<Overview, ApiError> {
    let mut overview = overview(state).await?;
    let file = seen_file(&state.runtime);
    let seen = spawn_blocking(move || seen_ids(&file)).await;
    let seen = seen.unwrap_or_default();
    overview.needs_you.retain(|entry| !seen.contains(&entry.id));
    Ok(overview)
}

fn seen_file(runtime: &AgentRuntime) -> PathBuf {
    runtime.config_dir().join("needs-you-seen.json")
}

/// Nothing, if there is no such file or it is damaged.
fn seen_ids(file: &Path) -> HashSet<String> {
    #[derive(Deserialize)]
    struct Saved {
        seen: HashSet<String>,
    }
    let saved = std::fs::read(file).ok();
    let saved = saved.and_then(|text| serde_json::from_slice::<Saved>(&text).ok());
    saved.map(|saved| saved.seen).unwrap_or_default()
}

async fn overview(state: &AppState) -> Result<Overview, ApiError> {
    let unavailable = || ApiError::internal("running_unavailable");
    let mut requests = requests_snapshot(&state.requests).await;
    requests.retain(|request| !request.state.is_terminal());
    let permissions = pending_permissions_snapshot(&state.permissions).await;
    let now_ms = Utc::now().timestamp_millis();
    let oldest_ms = now_ms - FORGET_AFTER.as_millis() as i64;
    let tasks = state.session_messages.with_store(move |store| {
        Ok((
            store.open_tasks()?,
            store.running_jobs()?,
            store.unsent_failed(oldest_ms, UNSENT_SHOWN)?,
        ))
    });
    let (tasks, mut waits, unsent) = tasks.await.map_err(|error| {
        tracing::warn!(%error, "helpers and jobs could not be read for the list of running turns");
        unavailable()
    })?;
    waits.retain(|job| job.wait.is_some());
    let ids: HashSet<SessionId> = requests
        .iter()
        .filter_map(|request| request.session_id)
        .chain(permissions.iter().filter_map(|asked| asked.session_id))
        .chain(tasks.iter().filter_map(|task| task.to_session))
        .chain(waits.iter().map(|job| job.session))
        .collect();
    let runtime = state.runtime.clone();
    let waiting = provider_wait::waiting(state).await.map_err(|error| {
        tracing::warn!(%error, "the waiting turns could not be read");
        unavailable()
    })?;
    let resting = waiting.iter().map(|waits| waits.id);
    let ids: Vec<_> = ids.into_iter().chain(resting).collect();
    let provider_logins = state.provider_logins.clone();
    let read = spawn_blocking(move || {
        let logins = spent_logins(&provider_logins.provider_env());
        (runtime.session_overview(&ids), logins)
    });
    let (sessions, logins) = match read.await {
        Ok((Ok(sessions), logins)) => (sessions, logins),
        Ok((Err(error), _)) => {
            tracing::warn!(%error, "the sessions could not be read for the list of running turns");
            return Err(unavailable());
        }
        Err(_) => return Err(unavailable()),
    };
    let facts = Facts {
        requests,
        permissions,
        tasks,
        waits,
        sessions,
        logins,
        waiting,
        unsent,
        now_ms,
    };
    Ok(facts.joined(&state.runtime))
}

/// The most failed messages that no session sent which one answer names.
const UNSENT_SHOWN: u32 = 200;

/// What the daemon knows at one moment.
struct Facts {
    /// The requests that did not end.
    requests: Vec<RequestStatus>,
    permissions: Vec<PermissionStatus>,
    /// What chats have given to helpers.
    tasks: Vec<SessionMessage>,
    /// The jobs that are no commands.
    waits: Vec<Job>,
    sessions: SessionOverview,
    logins: Vec<SpentLogin>,
    waiting: Vec<WaitingChat>,
    /// The messages that no session sent and that failed within the forget window.
    unsent: Vec<SessionMessage>,
    now_ms: i64,
}

impl Facts {
    fn joined(self, runtime: &AgentRuntime) -> Overview {
        let chats = self.sessions.sessions;
        let about = |chat: Option<SessionId>, id| {
            let known = chat.and_then(|chat| chats.get(&chat));
            Turn {
                chat,
                id,
                title: known.map(|chat| chat.title.clone()).unwrap_or_default(),
                folder: known.and_then(folder).map(str::to_owned),
            }
        };
        let wakes = self.requests.iter().filter(|request| request.wake);
        let wakes: HashSet<_> = wakes.map(|request| request.request_id).collect();
        let mut needs_you = Vec::new();
        for asked in self.permissions {
            let turn = about(asked.session_id, asked.request_id);
            let question = turn.needs_you(
                Kind::Question,
                asked.permission_id.to_string(),
                asked.created_at.timestamp_millis(),
                format!("It asks to use `{}`.", asked.tool),
            );
            needs_you.push(NeedsYou {
                tool: Some(asked.tool),
                room: asked.room,
                ..question
            });
        }
        let of_helpers: HashSet<_> = self.tasks.iter().map(|task| task.turn_id).collect();
        let mut running = Vec::new();
        for request in &self.requests {
            let signs = runtime.turn_signs(request.request_id);
            if let Some(signs) = &signs {
                let turn = || about(request.session_id, request.request_id);
                let is_helper = of_helpers.contains(&request.request_id);
                needs_you.extend(open_question(turn(), signs));
                needs_you.extend(silence(turn(), signs, is_helper));
            }
            let chat = request.session_id.and_then(|chat| chats.get(&chat));
            running.push(at_work(request, signs, chat));
        }

        let busy: HashSet<_> = self
            .requests
            .iter()
            .map(|request| request.session_id)
            .chain(self.waiting.iter().map(|waits| Some(waits.id)))
            .collect();
        let oldest_ms = self.now_ms - FORGET_AFTER.as_millis() as i64;
        let endings = self.sessions.bad_endings.into_iter();
        needs_you.extend(
            endings
                .filter(|(chat, ending)| {
                    ending.ended_ms >= oldest_ms
                        && !busy.contains(&Some(chat.id))
                        && kind_of(chat) == SessionKind::Chat
                })
                .map(failure),
        );
        // Their session is told of those it sent; these have nobody but a person.
        needs_you.extend(self.unsent.into_iter().map(unsent_failure));
        for entry in &mut needs_you {
            if entry.turn.is_some_and(|turn| wakes.contains(&turn)) {
                entry.text.insert_str(0, WOKEN);
            }
        }
        let resting = self.waiting.into_iter();
        running.extend(resting.map(|waits| {
            let chat = chats.get(&waits.id);
            at_rest(waits, chat)
        }));
        needs_you.extend(self.logins.into_iter().map(empty_plan));
        needs_you.sort_by_key(|entry| Reverse(entry.since_ms));
        let helpers = self.tasks.iter().map(|task| {
            let chat = task.to_session.and_then(|chat| chats.get(&chat));
            let tool = runtime
                .turn_signs(task.turn_id)
                .and_then(|signs| signs.tool);
            helper(task, chat, tool)
        });
        let helpers = helpers.collect();
        let waits = self.waits.into_iter().map(|job| {
            let title = chats.get(&job.session).map(|chat| chat.title.clone());
            Waits {
                job: job.number,
                chat: job.session,
                title: title.unwrap_or_default(),
                until_ms: jobs::shown_wait(&job)["until_ms"].take(),
                since_ms: job.started_ms,
                text: job.command,
            }
        });
        let waits = waits.collect();
        Overview {
            running,
            needs_you,
            helpers,
            waits,
        }
    }
}

/// The turn that an entry is about.
struct Turn {
    chat: Option<SessionId>,
    id: RequestId,
    title: String,
    folder: Option<String>,
}

impl Turn {
    /// `which` tells the entry from others of its kind in the same turn.
    fn needs_you(self, kind: Kind, which: String, since_ms: i64, text: String) -> NeedsYou {
        let chat = self.chat.map(|chat| chat.to_string()).unwrap_or_default();
        NeedsYou {
            id: format!("{}:{chat}:{}:{which}", kind.name(), self.id),
            kind,
            chat: self.chat,
            turn: Some(self.id),
            tool: None,
            message: None,
            room: None,
            title: self.title,
            folder: self.folder,
            since_ms,
            text,
            until_ms: None,
        }
    }
}

/// A message that no session sent and that failed. No session is told of it, so
/// it stands here with its id; a session's own messages are told to it instead.
fn unsent_failure(message: SessionMessage) -> NeedsYou {
    let SessionMessage {
        id,
        turn_id,
        from_label,
        state: _,
        reason,
        started_ms,
        finished_ms,
        ..
    } = message;
    let why = reason.as_deref().map(helpers::why).unwrap_or("it failed");
    let since_ms = finished_ms.unwrap_or_default();
    NeedsYou {
        id: format!("{}::{id}:{since_ms}", Kind::Failed.name()),
        kind: Kind::Failed,
        chat: None,
        // Only a turn that started is an execution.
        turn: started_ms.map(|_| turn_id),
        tool: None,
        message: Some(id),
        room: None,
        title: from_label,
        folder: None,
        since_ms,
        text: format!("A message that no session sent failed: {why}."),
        until_ms: None,
    }
}

fn open_question(turn: Turn, signs: &TurnSigns) -> Option<NeedsYou> {
    let (call, since_ms) = signs.question.clone()?;
    let text = "It asked something and waits for your answer.".into();
    Some(turn.needs_you(Kind::Question, call, since_ms, text))
}

/// Nobody has to care for a helper: its time runs out, and its sender is told.
fn silence(turn: Turn, signs: &TurnSigns, is_helper: bool) -> Option<NeedsYou> {
    let since_ms = (signs.silent && !is_helper).then_some(signs.last_heard_ms)?;
    let text = match &signs.tool {
        _ if signs.waits_for_disk => {
            "The disk with its folder does not answer. It goes on when the disk does.".into()
        }
        Some(tool) => format!("`{tool}` is still at work, and nothing came from it since."),
        None => "Nothing came from it since, and no tool is at work.".into(),
    };
    Some(turn.needs_you(Kind::Stuck, since_ms.to_string(), since_ms, text))
}

fn failure((chat, ending): (SessionSummary, BadEnding)) -> NeedsYou {
    let mut text = match (ending.outcome, ending.error) {
        (TurnEnding::Interrupted, _) => "Ocean stopped while it was at work.".into(),
        (TurnEnding::MaxTurns, _) => "It used up its model rounds.".into(),
        (TurnEnding::Repeat, _) => "It kept repeating the same step.".into(),
        (_, Some(error)) => format!("It failed: {error}"),
        (_, None) => "It failed.".into(),
    };
    if ending.wake {
        text.insert_str(0, WOKEN);
    }
    let turn = Turn {
        chat: Some(chat.id),
        id: ending.turn,
        folder: folder(&chat).map(str::to_owned),
        title: chat.title,
    };
    let since_ms = ending.ended_ms;
    turn.needs_you(Kind::Failed, since_ms.to_string(), since_ms, text)
}

fn empty_plan(login: SpentLogin) -> NeedsYou {
    let kind = Kind::PlanEmpty;
    let SpentLogin {
        provider,
        account,
        since_ms,
        until_ms,
    } = login;
    NeedsYou {
        id: format!("{}:{provider}:{account}:{since_ms}", kind.name()),
        kind,
        chat: None,
        turn: None,
        tool: None,
        message: None,
        room: None,
        title: provider,
        folder: None,
        since_ms,
        text: format!("The plan of the login `{account}` is used up."),
        until_ms: Some(until_ms),
    }
}

fn at_rest(waits: WaitingChat, chat: Option<&SessionSummary>) -> Running {
    let WaitingChat { id, shown, wake } = waits;
    Running {
        turn: shown.message,
        chat: Some(id),
        title: chat.map(|chat| chat.title.clone()).unwrap_or_default(),
        client: chat.and_then(|chat| chat.client_type.clone()),
        kind: chat.map_or(SessionKind::Chat, kind_of),
        model: Some(shown.model.clone()),
        folder: chat.and_then(folder).map(str::to_owned),
        state: json!("waiting"),
        started_ms: None,
        last_event_ms: None,
        tool: None,
        wake,
        waiting: Some(shown),
    }
}

fn at_work(
    request: &RequestStatus,
    signs: Option<TurnSigns>,
    chat: Option<&SessionSummary>,
) -> Running {
    let heard_ms = signs.as_ref().map(|signs| signs.last_heard_ms);
    let started = request.started_at.map(|at| at.timestamp_millis());
    Running {
        turn: request.request_id,
        chat: request.session_id,
        title: chat.map(|chat| chat.title.clone()).unwrap_or_default(),
        client: chat.and_then(|chat| chat.client_type.clone()),
        kind: chat.map_or(SessionKind::Headless, kind_of),
        model: chat.map(|chat| chat.model.clone()),
        folder: chat.and_then(folder).map(str::to_owned),
        state: json!(request.state),
        started_ms: started,
        last_event_ms: heard_ms.or(started),
        tool: signs.and_then(|signs| signs.tool),
        wake: request.wake,
        waiting: None,
    }
}

fn helper(task: &SessionMessage, chat: Option<&SessionSummary>, tool: Option<String>) -> Helper {
    let title = chat.map(|chat| chat.title.clone());
    let doing = match (task.state, tool) {
        (SessionMessageState::Queued, _) => "waits to start".into(),
        (SessionMessageState::Waiting, _) => match task.reason.as_deref() {
            Some(SessionMessage::QUESTION) => "waits for an answer".into(),
            _ => "waits for its helpers".into(),
        },
        (_, Some(tool)) => format!("uses {tool}"),
        (_, None) => "thinks".into(),
    };
    Helper {
        id: task.id,
        chat: task.from_session,
        session: task.to_session,
        title: title.unwrap_or_else(|| helpers::title_of(task)),
        doing,
        since_ms: task.created_ms,
    }
}

fn kind_of(chat: &SessionSummary) -> SessionKind {
    let client = chat.client_type.as_deref();
    let messages = chat.user_messages.unwrap_or_default();
    classify_session(client, messages, folder(chat).unwrap_or_default()).kind
}

fn folder(chat: &SessionSummary) -> Option<&str> {
    let folder = chat.cwd.as_ref().or(chat.workspace_root.as_ref());
    folder.map(String::as_str)
}
