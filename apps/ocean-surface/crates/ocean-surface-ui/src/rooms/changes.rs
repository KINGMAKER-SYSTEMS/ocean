//! Keeps the room list right after it was loaded once: `GET /v1/rooms/changes` sends the
//! row of each room that changes.

use std::collections::HashMap;

use futures_util::{
    future::{abortable, select, AbortHandle, Either},
    stream, StreamExt,
};
use gloo_net::eventsource::{futures::EventSource, State};
use gloo_timers::future::TimeoutFuture;
use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen_futures::spawn_local;

use super::{
    merge_room_read_summaries, read_summaries_from_wire, Room, RoomReadStateWire, RoomReadSummary,
    Rooms,
};

/// How long the changes may take to connect before the list is loaded without them.
const PATIENCE_MS: u32 = 2_000;
/// An Ocean that has no such route, or does not answer, is asked again after this.
const PAUSE_MS: u32 = 8_000;

/// A room as the list has it now.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(super) struct RoomChange {
    key: String,
    #[serde(default)]
    last_seq: Option<String>,
    #[serde(default)]
    read_seq: Option<String>,
    /// `None` for a room that left the list.
    room: Option<Room>,
}

impl RoomChange {
    fn read_summary(&self) -> Result<HashMap<String, RoomReadSummary>, String> {
        read_summaries_from_wire(&[RoomReadStateWire {
            room_id: self.key.clone(),
            latest_seq: self.last_seq.clone(),
            read_seq: self.read_seq.clone(),
        }])
    }
}

/// The rows after a change, newest first as Ocean sorts them. While there are more rooms
/// than these, a room that would come after the last row stays off the list, because
/// others belong before it.
fn with_change(mut rows: Vec<Room>, more: bool, change: &RoomChange) -> Vec<Room> {
    let before = rows.len();
    rows.retain(|row| row.id != change.key);
    let listed = rows.len() < before;
    if let Some(room) = &change.room {
        let place = rows
            .iter()
            .position(|row| (&room.updated_at, &row.id) > (&row.updated_at, &room.id));
        match place {
            Some(place) => rows.insert(place, room.clone()),
            None if listed || !more => rows.push(room.clone()),
            None => {}
        }
    }
    rows
}

impl Rooms {
    /// Loads the list and keeps it right until the handle is aborted.
    pub(crate) fn follow_list(&self) -> AbortHandle {
        let rooms = *self;
        let (task, stop) = abortable(async move {
            let mut loaded = false;
            loop {
                // A browser has few connections for all its tabs, and nobody looks.
                while document().hidden() {
                    TimeoutFuture::new(1_000).await;
                }
                rooms.follow_changes(&mut loaded).await;
                if !document().hidden() {
                    TimeoutFuture::new(PAUSE_MS).await;
                    rooms.device.find_computer().await;
                }
            }
        });
        spawn_local(async move {
            let _ = task.await;
        });
        stop
    }

    /// Until the connection is given up. The list is loaded once there is one, so that
    /// no change falls between the two, and again each time the browser connects anew.
    async fn follow_changes(&self, loaded: &mut bool) {
        let mut current = false;
        let mut load = |current: &mut bool| {
            if *loaded {
                self.fetch_rooms_silent();
            } else {
                self.fetch_rooms();
            }
            *loaded = true;
            *current = true;
        };
        let events = EventSource::new(&format!("{}/v1/rooms/changes", self.base()));
        let Ok(mut events) = events else {
            return load(&mut current);
        };
        let (Ok(ready), Ok(changes)) = (events.subscribe("ready"), events.subscribe("room_change"))
        else {
            return load(&mut current);
        };
        let mut messages = stream::select(ready, changes);
        while !document().hidden() {
            match select(messages.next(), TimeoutFuture::new(PATIENCE_MS)).await {
                Either::Left((Some(Ok((name, message))), _)) => {
                    if name == "ready" {
                        load(&mut current);
                        continue;
                    }
                    let change = message.data().as_string();
                    let change = change.and_then(|data| serde_json::from_str(&data).ok());
                    match change {
                        Some(change) => self.list_changed(change),
                        None => log::warn!("a change of the room list could not be read"),
                    }
                }
                Either::Left(_) | Either::Right(_) => {
                    let closed = events.state() == State::Closed;
                    if !current {
                        load(&mut current);
                    }
                    if closed {
                        return;
                    }
                }
            }
        }
    }

    fn list_changed(&self, change: RoomChange) {
        self.apply_change(&change);
        self.changes_since_load.update_value(|changes| {
            changes.insert(change.key.clone(), change);
        });
    }

    /// The answer to a list request may be older than changes that came before it.
    pub(super) fn changes_after_load(&self) {
        for change in self.changes_since_load.get_value().values() {
            self.apply_change(change);
        }
    }

    fn apply_change(&self, change: &RoomChange) {
        let Ok(summary) = change.read_summary() else {
            log::warn!("a change of the room list has a number that is none");
            return;
        };
        let more = self.list_paging.with_untracked(|paging| paging.has_more());
        let rows = with_change(self.list.get_untracked(), more, change);
        self.read_summaries.update(|current| {
            *current = merge_room_read_summaries(current, &rows, &summary);
        });
        self.list.set(rows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(key: &str, updated_at: &str) -> RoomChange {
        serde_json::from_value(serde_json::json!({
            "key": key,
            "last_seq": "7",
            "read_seq": null,
            "room": { "id": key, "name": "Renamed", "updated_at": updated_at },
        }))
        .unwrap()
    }

    fn rows(rooms: &[(&str, &str)]) -> Vec<Room> {
        rooms
            .iter()
            .map(|(key, updated_at)| change(key, updated_at).room.unwrap())
            .collect()
    }

    fn keys(rows: &[Room]) -> Vec<&str> {
        rows.iter().map(|row| row.id.as_str()).collect()
    }

    const NOON: &str = "2026-12-25T12:00:00Z";
    const ONE: &str = "2026-12-25T13:00:00Z";
    const TWO: &str = "2026-12-25T14:00:00Z";
    const THREE: &str = "2026-12-25T15:00:00Z";

    #[test]
    fn a_change_moves_its_room_and_no_other() {
        let list = rows(&[("a", TWO), ("b", ONE), ("c", NOON)]);
        let after = with_change(list.clone(), true, &change("c", THREE));
        assert_eq!(keys(&after), ["c", "a", "b"]);
        assert_eq!(after[0].name, "Renamed");
        // Read or muted: the row is new and its time is not.
        assert_eq!(
            keys(&with_change(list.clone(), true, &change("c", NOON))),
            ["a", "b", "c"]
        );
        // Ocean sorts rooms of the same time by their key.
        assert_eq!(
            keys(&with_change(list.clone(), false, &change("aa", TWO))),
            ["a", "aa", "b", "c"]
        );
        assert_eq!(
            keys(&with_change(list, false, &change("0", TWO))),
            ["0", "a", "b", "c"]
        );
    }

    #[test]
    fn a_room_beyond_the_loaded_rows_waits_for_load_more() {
        let list = rows(&[("a", THREE), ("b", TWO)]);
        let old = change("old", NOON);
        assert_eq!(keys(&with_change(list.clone(), true, &old)), ["a", "b"]);
        assert_eq!(
            keys(&with_change(list.clone(), false, &old)),
            ["a", "b", "old"]
        );
        let busy = change("old", THREE);
        assert_eq!(keys(&with_change(list, true, &busy)), ["a", "old", "b"]);
    }

    #[test]
    fn a_room_that_left_the_list_is_gone() {
        let gone: RoomChange =
            serde_json::from_str(r#"{"key":"a","last_seq":null,"read_seq":null,"room":null}"#)
                .unwrap();
        let list = rows(&[("a", TWO), ("b", ONE)]);
        assert_eq!(keys(&with_change(list, false, &gone)), ["b"]);
    }

    /// A newer message makes the room unread without another load of the list.
    #[test]
    fn a_change_brings_what_is_unread() {
        let read = RoomReadSummary {
            latest_seq: Some(5),
            read_seq: Some(5),
        };
        let current = HashMap::from([("a".to_string(), read), ("b".to_string(), read)]);
        let list = rows(&[("a", TWO), ("b", ONE)]);
        let summary = change("b", THREE).read_summary().unwrap();
        let after = merge_room_read_summaries(&current, &list, &summary);
        assert!(!super::super::room_has_durable_unread(after.get("a")));
        assert!(super::super::room_has_durable_unread(after.get("b")));
        assert_eq!(after["b"].read_seq, Some(5));
    }
}
