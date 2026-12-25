//! `GET /v1/rooms/persistent/{key}/events`: what an open view of one room shows, as it
//! changes. One task per view, which reads the database after a hint and sends what is
//! new. The database is the truth; the hints only say when to look.

use std::{collections::HashMap, convert::Infallible};

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::sse::{Event, KeepAlive, Sse},
    Json,
};
use ocean_core::{RoomAccessProjection, RoomAccessState, RoomAgentRun, RoomKey, RoomMessage};
use ocean_store::{RoomReader, RoomStoreError};
use serde_json::json;
use tokio::sync::mpsc;
use tokio_stream::{wrappers::ReceiverStream, Stream, StreamExt};

use super::{
    live_room_read_cursor_principal, local_room_read_cursor_principal, projected_room_message,
    room_store_error_response, RoomReadCursorBody,
};
use crate::{
    room_agent_runs::ROOM_RUNS_LIMIT,
    room_wakes::{MissedHints, RoomHint, RoomWatcher},
    rooms::Rooms,
    sse_until_shutdown, AppState, SSE_KEEPALIVE_INTERVAL,
};

/// Messages that one read of the database takes.
const PAGE: usize = 128;
/// Frames that wait for a slow client before its view reads on.
const WAITING_FRAMES: usize = 64;

#[derive(Debug, serde::Deserialize, Default)]
pub(crate) struct RoomEventsQuery {
    /// Replay starts strictly after this room-scoped sequence number.
    #[serde(default)]
    pub(super) after_seq: Option<u64>,
}

type RoomEventsError = (StatusCode, Json<serde_json::Value>);

fn room_events_error(status: StatusCode, code: &str, error: impl Into<String>) -> RoomEventsError {
    (
        status,
        Json(json!({ "ok": false, "code": code, "error": error.into() })),
    )
}

pub(super) fn room_resume_seq(
    headers: &HeaderMap,
    query: &RoomEventsQuery,
) -> Result<Option<u64>, RoomEventsError> {
    let Some(raw) = headers.get("last-event-id") else {
        return Ok(query.after_seq);
    };
    raw.to_str()
        .ok()
        .and_then(|value| value.parse().ok())
        .map(Some)
        .ok_or_else(|| {
            room_events_error(
                StatusCode::BAD_REQUEST,
                "invalid_last_event_id",
                "Last-Event-ID must be an unsigned integer",
            )
        })
}

/// Durable replay after `after_seq` or `Last-Event-ID`, then the live tail:
/// `room_message` with the number as `id`, and without an `id` `room_access`,
/// `room_read_cursor` and `room_agent_run`, each when it differs from the last one that
/// this stream sent. `room_access` comes first.
pub(crate) async fn room_events(
    State(state): State<AppState>,
    Path(raw_key): Path<String>,
    Query(query): Query<RoomEventsQuery>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, RoomEventsError> {
    let resume = room_resume_seq(&headers, &query)?;
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        return Err(room_events_error(
            StatusCode::BAD_REQUEST,
            "invalid_room_key",
            "invalid room key; must be non-empty",
        ));
    }
    let room = RoomKey::new(trimmed);
    if room.as_str().starts_with("call:") {
        return Err(room_events_error(
            StatusCode::BAD_REQUEST,
            "call_room_events_unsupported",
            "call-prefixed rooms do not support room event streams",
        ));
    }
    let frames = open_view(&state.rooms, &room, resume)
        .map_err(room_store_error_response)?
        .ok_or_else(|| {
            room_events_error(
                StatusCode::NOT_FOUND,
                "room_not_found",
                format!("no open room with key '{room}'"),
            )
        })?
        .map(|frame| Ok(frame.into_event()));
    Ok(Sse::new(sse_until_shutdown(frames, state.shutdown.clone()))
        .keep_alive(KeepAlive::new().interval(SSE_KEEPALIVE_INTERVAL)))
}

/// `None` if no open room has this key.
pub(super) fn open_view(
    rooms: &Rooms,
    room: &RoomKey,
    resume: Option<u64>,
) -> Result<Option<ReceiverStream<RoomFrame>>, RoomStoreError> {
    // Before the first read, so that nothing falls between it and the hints.
    let watcher = rooms.wakes().watch(room);
    let state = match rooms.read(|store| RoomState::read(store, room)) {
        Ok(state) if state.access.is_some() => state,
        Ok(_) | Err(RoomStoreError::UnknownRoom(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    let (frames, view) = mpsc::channel(WAITING_FRAMES);
    tokio::spawn(
        RoomView {
            rooms: rooms.clone(),
            room: room.clone(),
            last_seq: resume,
            access: None,
            cursor: None,
            runs: HashMap::new(),
            frames,
        }
        .run(watcher, state),
    );
    Ok(Some(ReceiverStream::new(view)))
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum RoomFrame {
    Message(RoomMessage),
    Access(RoomAccessProjection),
    ReadCursor(RoomReadCursorBody),
    AgentRun(RoomAgentRun),
}

impl RoomFrame {
    fn into_event(self) -> Event {
        let event = Event::default();
        let (event, data) = match self {
            Self::Message(message) => (
                event.id(message.seq.to_string()).event("room_message"),
                serde_json::to_string(&projected_room_message(message)),
            ),
            Self::Access(access) => (event.event("room_access"), serde_json::to_string(&access)),
            Self::ReadCursor(cursor) => (
                event.event("room_read_cursor"),
                serde_json::to_string(&cursor),
            ),
            Self::AgentRun(run) => (event.event("room_agent_run"), serde_json::to_string(&run)),
        };
        event.data(data.expect("a frame is plain data"))
    }
}

/// What a view shows besides the messages.
struct RoomState {
    /// `None` once the room is closed: its last state stays on the screen.
    access: Option<RoomAccessProjection>,
    /// `None` while nobody can say how far the owner has read. A shared room that is not
    /// connected has no answer: the local cursor was never written for it, and showing
    /// it would clear the real one until the room is back.
    cursor: Option<RoomReadCursorBody>,
    runs: Vec<RoomAgentRun>,
}

impl RoomState {
    fn read(store: &RoomReader, room: &RoomKey) -> Result<Self, RoomStoreError> {
        let runs = store.room_agent_runs(room, ROOM_RUNS_LIMIT)?;
        if !store.is_open(room)? {
            return Ok(Self {
                access: None,
                cursor: None,
                runs,
            });
        }
        let access = store.room_access(room)?;
        let read_seq = match access.state {
            RoomAccessState::Local => Some(
                store
                    .room_read_cursor(room, local_room_read_cursor_principal())?
                    .read_seq,
            ),
            RoomAccessState::Live => Some(match live_room_read_cursor_principal(store, room)? {
                Some(principal) => {
                    store
                        .room_read_cursor(room, &principal)?
                        .mirrored_upstream_read_seq
                }
                None => None,
            }),
            RoomAccessState::Connecting
            | RoomAccessState::Recovering
            | RoomAccessState::Revoked => None,
        };
        Ok(Self {
            access: Some(access),
            cursor: read_seq.map(|read_seq| RoomReadCursorBody {
                room_id: room.to_string(),
                // A number of JavaScript cannot hold every value.
                read_seq: read_seq.map(|seq| seq.to_string()),
            }),
            runs,
        })
    }
}

/// Why a view ends. The client connects again if it is still there.
enum Ended {
    ClientGone,
    Failed(RoomStoreError),
}

impl From<RoomStoreError> for Ended {
    fn from(error: RoomStoreError) -> Self {
        Self::Failed(error)
    }
}

struct RoomView {
    rooms: Rooms,
    room: RoomKey,
    last_seq: Option<u64>,
    // What the client was last told.
    access: Option<RoomAccessProjection>,
    cursor: Option<RoomReadCursorBody>,
    runs: HashMap<String, RoomAgentRun>,
    frames: mpsc::Sender<RoomFrame>,
}

impl RoomView {
    async fn run(mut self, watcher: RoomWatcher, state: RoomState) {
        if let Err(Ended::Failed(error)) = self.follow(watcher, state).await {
            tracing::warn!(room = %self.room, %error, "a view of a room could not be read");
        }
    }

    /// Goes on after the room is closed, until the client leaves: the work of an agent
    /// can still end then, and a client that loses the stream would try to come back.
    async fn follow(&mut self, mut watcher: RoomWatcher, state: RoomState) -> Result<(), Ended> {
        self.send_state(state).await?;
        self.send_messages().await?;
        loop {
            let first = tokio::select! {
                _ = self.frames.closed() => return Err(Ended::ClientGone),
                hint = watcher.next() => hint,
            };
            let mut stale = Stale::default();
            stale.add(first, self.last_seq);
            // One look at the database is enough for all the hints that are there.
            while let Some(hint) = watcher.waiting() {
                stale.add(hint, self.last_seq);
            }
            if stale.messages {
                self.send_messages().await?;
            }
            if stale.state {
                let state = self
                    .rooms
                    .read(|store| RoomState::read(store, &self.room))?;
                self.send_state(state).await?;
            }
        }
    }

    async fn send_messages(&mut self) -> Result<(), Ended> {
        loop {
            let page = self.rooms.read(|store| {
                store.transcript_page_including_closed(&self.room, self.last_seq, Some(PAGE))
            })?;
            for message in page.messages {
                let seq = message.seq;
                self.send(RoomFrame::Message(message)).await?;
                self.last_seq = Some(seq);
            }
            if !page.has_more {
                return Ok(());
            }
        }
    }

    async fn send_state(&mut self, state: RoomState) -> Result<(), Ended> {
        if let Some(access) = state.access {
            if self.access.as_ref() != Some(&access) {
                self.access = Some(access.clone());
                self.send(RoomFrame::Access(access)).await?;
            }
        }
        if let Some(cursor) = state.cursor {
            if self.cursor.as_ref() != Some(&cursor) {
                self.cursor = Some(cursor.clone());
                self.send(RoomFrame::ReadCursor(cursor)).await?;
            }
        }
        for run in state.runs {
            if self.runs.get(&run.run_id) != Some(&run) {
                self.runs.insert(run.run_id.clone(), run.clone());
                self.send(RoomFrame::AgentRun(run)).await?;
            }
        }
        Ok(())
    }

    async fn send(&self, frame: RoomFrame) -> Result<(), Ended> {
        self.frames.send(frame).await.map_err(|_| Ended::ClientGone)
    }
}

/// What a view has to read again.
#[derive(Default)]
struct Stale {
    messages: bool,
    state: bool,
}

impl Stale {
    fn add(&mut self, hint: Result<RoomHint, MissedHints>, last_seq: Option<u64>) {
        match hint {
            Ok(RoomHint::Message(seq)) => self.messages |= Some(seq) > last_seq,
            Ok(RoomHint::Access | RoomHint::Cursor) => self.state = true,
            Err(MissedHints) => (self.messages, self.state) = (true, true),
        }
    }
}
