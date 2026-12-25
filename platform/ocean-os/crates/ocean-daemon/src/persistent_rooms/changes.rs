//! `GET /v1/rooms/changes`: the rows of the room list that change, for a client that has
//! loaded the list once.

use std::{convert::Infallible, time::Duration};

use axum::{
    extract::State,
    response::sse::{Event, KeepAlive, Sse},
};
use ocean_core::{Room, RoomAccessState, RoomKey};
use ocean_store::{RoomReader, RoomStoreError};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_stream::{wrappers::ReceiverStream, Stream, StreamExt};

use super::{local_room_read_cursor_principal, PersistentRoomReadState};
use crate::{
    room_wakes::RoomChanges, rooms::Rooms, sse_until_shutdown, AppState, SSE_KEEPALIVE_INTERVAL,
};

/// A room that changes all the time is sent this often.
const PAUSE: Duration = Duration::from_secs(1);

/// One row of the room list, as `GET /v1/rooms/persistent` answers it.
pub(super) struct RoomRow {
    pub(super) room: Value,
    pub(super) read_state: PersistentRoomReadState,
}

impl RoomRow {
    pub(super) fn read(store: &RoomReader, room: &Room) -> Result<Self, RoomStoreError> {
        let key = &room.id;
        let access = store.room_access(key)?;
        let (principal, latest_seq) = match access.state {
            RoomAccessState::Local => (
                Some(local_room_read_cursor_principal().to_string()),
                store.room_latest_attention_seq(key)?,
            ),
            RoomAccessState::Live
            | RoomAccessState::Connecting
            | RoomAccessState::Recovering
            | RoomAccessState::Revoked => (
                store
                    .room_credential(key)?
                    .map(|credential| credential.local_human_member_id),
                access.last_confirmed_global_sequence,
            ),
        };
        let read_seq = match principal {
            Some(principal) => {
                let cursor = store.room_read_cursor(key, &principal)?;
                match access.state {
                    RoomAccessState::Local => cursor.read_seq,
                    _ => cursor.mirrored_upstream_read_seq,
                }
            }
            None => None,
        };
        // Owner-local preferences are shown with the room.
        let prefs = store.room_prefs(key)?;
        let mut room = serde_json::to_value(room).expect("a room is plain data");
        room["muted"] = json!(prefs.muted);
        room["archived"] = json!(prefs.archived);
        Ok(Self {
            room,
            read_state: PersistentRoomReadState {
                room_id: key.to_string(),
                latest_seq: latest_seq.map(|seq| seq.to_string()),
                read_seq: read_seq.map(|seq| seq.to_string()),
            },
        })
    }
}

/// `ready` once, when no later change can be missed: load the list then. After it a
/// `room_change` for each room that changes, at most once a second for the same room.
/// It has the `key`, the row as the list has it now, and in `last_seq` and `read_seq`
/// what the list has in `read_states`. `room` is `null` for a room that left the list.
pub(crate) async fn room_changes(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let events = list_events(&state.rooms).map(Ok);
    Sse::new(sse_until_shutdown(events, state.shutdown.clone()))
        .keep_alive(KeepAlive::new().interval(SSE_KEEPALIVE_INTERVAL))
}

pub(super) fn list_events(rooms: &Rooms) -> impl Stream<Item = Event> {
    let changes = follow(rooms).map(|change| {
        Event::default()
            .event("room_change")
            .data(change.to_string())
    });
    tokio_stream::once(Event::default().event("ready").data("{}")).chain(changes)
}

pub(super) fn follow(rooms: &Rooms) -> ReceiverStream<Value> {
    let (sender, receiver) = mpsc::channel(64);
    let changes = rooms.wakes().changes();
    tokio::spawn(send_changes(rooms.clone(), changes, sender));
    ReceiverStream::new(receiver)
}

async fn send_changes(rooms: Rooms, mut changes: RoomChanges, sender: mpsc::Sender<Value>) {
    loop {
        let keys = tokio::select! {
            _ = sender.closed() => return,
            keys = changes.next() => keys,
        };
        let rows = rooms.read(|store| {
            keys.iter()
                .map(|key| room_change(store, key))
                .collect::<Result<Vec<_>, _>>()
        });
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                // The client connects again and loads the list.
                tracing::warn!(%error, "changes of the room list could not be read");
                return;
            }
        };
        for row in rows {
            if sender.send(row).await.is_err() {
                return;
            }
        }
        tokio::select! {
            _ = sender.closed() => return,
            _ = tokio::time::sleep(PAUSE) => {}
        }
    }
}

fn room_change(store: &RoomReader, key: &RoomKey) -> Result<Value, RoomStoreError> {
    let Some(room) = store.load_room(key, false)? else {
        return Ok(json!({ "key": key, "last_seq": null, "read_seq": null, "room": null }));
    };
    let row = RoomRow::read(store, &room)?;
    Ok(json!({
        "key": key,
        "last_seq": row.read_state.latest_seq,
        "read_seq": row.read_state.read_seq,
        "room": row.room,
    }))
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use ocean_core::{
        RoomMessageKind, RoomParticipantKind, RoomPrefs, RoomReadCursorUpdateRequest,
    };
    use ocean_store::{RoomStore as _, RoomWriter};

    use super::*;

    async fn next(changes: &mut ReceiverStream<Value>) -> Value {
        tokio::time::timeout(Duration::from_secs(60), changes.next())
            .await
            .expect("no change was sent")
            .expect("the changes ended")
    }

    fn say(rooms: &Rooms, key: &RoomKey) {
        let message = rooms.write(|store| {
            store.append_message(
                key,
                "human",
                RoomParticipantKind::Human,
                RoomMessageKind::Message,
                "hello",
                Utc::now(),
            )
        });
        rooms.wakes().message(key, &message.unwrap());
    }

    /// What a client needs to keep its list right without loading it again.
    #[tokio::test(start_paused = true)]
    async fn a_change_brings_the_row_of_the_list() {
        let rooms = Rooms::new(RoomWriter::open_in_memory().unwrap());
        let (floor, quiet) = (RoomKey::new("floor"), RoomKey::new("quiet"));
        for key in [&floor, &quiet] {
            rooms
                .write(|store| store.create(key.clone(), "Room", None, Utc::now()))
                .unwrap();
        }
        let mut changes = follow(&rooms);

        say(&rooms, &floor);
        let change = next(&mut changes).await;
        assert_eq!(change["key"], "floor");
        assert_eq!(change["last_seq"], "0");
        assert_eq!(change["read_seq"], Value::Null);
        assert_eq!(change["room"]["id"], "floor");
        assert_eq!(change["room"]["name"], "Room");
        assert_eq!(change["room"]["muted"], false);

        rooms.write(|store| {
            let read = RoomReadCursorUpdateRequest { read_seq: 0 };
            store
                .update_room_read_cursor(&floor, local_room_read_cursor_principal(), read)
                .unwrap();
            let prefs = RoomPrefs {
                muted: true,
                archived: false,
            };
            store.put_room_prefs(&floor, &prefs).unwrap();
        });
        rooms.wakes().cursor(&floor);
        let change = next(&mut changes).await;
        assert_eq!(change["read_seq"], "0");
        assert_eq!(change["room"]["muted"], true);

        rooms.write(|store| store.close(&floor)).unwrap();
        rooms.wakes().access(&floor);
        let gone = next(&mut changes).await;
        assert_eq!(gone["key"], "floor");
        assert_eq!(gone["room"], Value::Null);
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_room_is_sent_once_a_second_and_its_last_change_is_not_lost() {
        let rooms = Rooms::new(RoomWriter::open_in_memory().unwrap());
        let floor = RoomKey::new("floor");
        rooms
            .write(|store| store.create(floor.clone(), "Room", None, Utc::now()))
            .unwrap();
        let mut changes = follow(&rooms);
        let begun = tokio::time::Instant::now();
        let mut sent = 0;
        for _ in 0..3_000 {
            say(&rooms, &floor);
            tokio::time::sleep(Duration::from_millis(1)).await;
            while let Some(Some(_)) = futures::FutureExt::now_or_never(changes.next()) {
                sent += 1;
            }
        }
        assert!((2..=4).contains(&sent), "{sent} in {:?}", begun.elapsed());
        assert_eq!(next(&mut changes).await["last_seq"], "2999");
    }
}
