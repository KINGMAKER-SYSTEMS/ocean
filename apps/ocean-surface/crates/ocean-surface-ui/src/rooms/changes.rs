//! Keeps the room list right after it was loaded once: `GET /v1/rooms/changes` sends the
//! row of each room that changes.

use std::collections::HashMap;

use futures_util::{
    future::{abortable, join, select, AbortHandle, Either},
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

/// The events that `GET /v1/rooms/changes` and, with `list=true`, the stream of a room
/// send about the list.
pub(super) const LIST_EVENTS: [&str; 2] = ["ready", "room_change"];
/// How long the changes may take to connect before the list is loaded without them.
const PATIENCE_MS: f64 = 2_000.0;
/// An Ocean that has no such route, or does not answer, is asked again after this.
pub(super) const PAUSE_MS: f64 = 8_000.0;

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

/// The connection that brings the changes of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ListStream {
    /// `GET /v1/rooms/changes`.
    Own,
    /// The one of the open room, by its generation.
    Room(u64),
}

/// When the list has to be loaded. Times are in milliseconds.
#[derive(Debug, Default)]
pub(super) struct ListLoads {
    /// The one that keeps the list right now.
    stream: Option<ListStream>,
    due: Option<f64>,
    /// Only the first load shows that it is under way, or why it failed.
    asked: bool,
}

impl ListLoads {
    /// A page that begins to show the list loads it once a stream is ready, or without.
    fn begin(&mut self, now: f64) {
        self.asked = false;
        self.due = Some(now + PATIENCE_MS);
    }

    /// A stream is about to connect, and the list is loaded when it is ready.
    fn connecting(&mut self, now: f64) {
        if self.stream.is_none() {
            self.due = Some(now + PATIENCE_MS);
        }
    }

    /// From now on `stream` brings every change. What came before may be missing.
    fn ready(&mut self, stream: ListStream, now: f64) {
        self.stream = Some(stream);
        self.due = Some(now);
    }

    /// Without a stream the list is loaded again and again, first at `at`.
    fn lost(&mut self, stream: ListStream, at: f64) {
        if self.stream.is_none_or(|current| current == stream) {
            self.stream = None;
            self.load_by(at);
        }
    }

    pub(super) fn sent(&mut self, now: f64) {
        self.asked = true;
        self.due = self.stream.is_none().then_some(now + PAUSE_MS);
    }

    pub(super) fn failed(&mut self, now: f64) {
        self.load_by(now + PAUSE_MS);
    }

    fn load_by(&mut self, at: f64) {
        self.due = Some(self.due.map_or(at, |due| due.min(at)));
    }
}

pub(super) fn now() -> f64 {
    js_sys::Date::now()
}

impl Rooms {
    /// Loads the list and keeps it right until the handle is aborted.
    pub(crate) fn follow_list(&self) -> AbortHandle {
        let rooms = *self;
        rooms.list_loads.update_value(|loads| loads.begin(now()));
        let (task, stop) = abortable(join(rooms.load_when_due(), rooms.follow_changes()));
        spawn_local(async move {
            let _ = task.await;
        });
        stop
    }

    async fn load_when_due(self) {
        loop {
            self.load_if_due();
            TimeoutFuture::new(1_000).await;
        }
    }

    fn load_if_due(&self) {
        let (due, asked) = self
            .list_loads
            .with_value(|loads| (loads.due.is_some_and(|due| due <= now()), loads.asked));
        if !due || document().hidden() {
            return;
        }
        if asked {
            self.fetch_rooms_silent();
        } else {
            self.fetch_rooms();
        }
    }

    /// A browser has six connections for all its tabs. So a page has one that brings
    /// changes of rooms: an open room's brings those of the list too, and a page that
    /// nobody sees gives its own up.
    async fn follow_changes(self) {
        let wanted = || !document().hidden() && self.open_key.get_untracked().is_none();
        loop {
            if !wanted() {
                TimeoutFuture::new(1_000).await;
                continue;
            }
            self.list_loads
                .update_value(|loads| loads.connecting(now()));
            self.read_changes(wanted).await;
            let wait = if wanted() { 0.0 } else { PATIENCE_MS };
            self.list_stream_lost(ListStream::Own, wait);
            if wanted() {
                TimeoutFuture::new(PAUSE_MS as u32).await;
                self.device.find_computer().await;
            }
        }
    }

    /// Until the connection is not wanted any more or is given up.
    async fn read_changes(&self, wanted: impl Fn() -> bool) {
        let events = EventSource::new(&format!("{}/v1/rooms/changes", self.base()));
        let Ok(mut events) = events else { return };
        let subscribed: Result<Vec<_>, _> = LIST_EVENTS
            .into_iter()
            .map(|name| events.subscribe(name))
            .collect();
        let Ok(subscribed) = subscribed else { return };
        let mut messages = stream::select_all(subscribed);
        while wanted() {
            // Soon given up, because a room that opens needs the connection.
            let next = select(messages.next(), TimeoutFuture::new(500));
            if let Either::Left((Some(Ok((name, message))), _)) = next.await {
                self.list_event(ListStream::Own, &name, message.data().as_string());
                continue;
            }
            match events.state() {
                State::Open => {}
                State::Connecting => self.list_stream_lost(ListStream::Own, PAUSE_MS),
                State::Closed => return,
            }
        }
    }

    /// Whether the event is about the list. The browser connects again on its own, and
    /// then `ready` comes once more.
    pub(super) fn list_event(&self, stream: ListStream, name: &str, data: Option<String>) -> bool {
        match name {
            "ready" => {
                self.list_loads
                    .update_value(|loads| loads.ready(stream, now()));
                self.load_if_due();
            }
            "room_change" => match data.and_then(|data| serde_json::from_str(&data).ok()) {
                Some(change) => self.list_changed(change),
                None => log::warn!("a change of the room list could not be read"),
            },
            _ => return false,
        }
        true
    }

    /// The list is loaded without a stream after `wait` milliseconds.
    pub(super) fn list_stream_lost(&self, stream: ListStream, wait: f64) {
        self.list_loads
            .update_value(|loads| loads.lost(stream, now() + wait));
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

    fn due(loads: &ListLoads, now: f64) -> bool {
        loads.due.is_some_and(|due| due <= now)
    }

    #[test]
    fn a_list_that_a_stream_keeps_right_is_loaded_once() {
        let mut loads = ListLoads::default();
        loads.begin(0.0);
        assert!(!due(&loads, 100.0), "the stream may be ready soon");
        loads.ready(ListStream::Own, 100.0);
        assert!(due(&loads, 100.0));
        loads.sent(100.0);
        assert!(!due(&loads, 1e9));
        // The browser has connected again.
        loads.ready(ListStream::Own, 2e9);
        assert!(due(&loads, 2e9));
    }

    #[test]
    fn a_request_that_failed_is_repeated_while_the_stream_stays_open() {
        let mut loads = ListLoads::default();
        loads.ready(ListStream::Own, 0.0);
        for sent in [0.0, 9_000.0, 18_000.0] {
            loads.sent(sent);
            loads.failed(sent + 500.0);
            assert!(!due(&loads, sent + PAUSE_MS));
            assert!(due(&loads, sent + 500.0 + PAUSE_MS));
        }
    }

    /// The answer may be older than what the stream brings.
    #[test]
    fn a_request_from_before_the_stream_was_ready_is_not_enough() {
        let mut loads = ListLoads::default();
        loads.begin(0.0);
        loads.sent(50.0);
        loads.ready(ListStream::Own, 100.0);
        assert!(due(&loads, 100.0));
    }

    #[test]
    fn an_ocean_without_the_route_is_asked_for_the_list_again_and_again() {
        let mut loads = ListLoads::default();
        loads.begin(0.0);
        for begun in [0.0, 8_000.0, 16_000.0] {
            loads.connecting(begun);
            loads.lost(ListStream::Own, begun + 10.0);
            assert!(due(&loads, begun + 10.0));
            loads.sent(begun + 10.0);
            assert!(!due(&loads, begun + 7_000.0));
        }
    }

    #[test]
    fn an_open_room_takes_the_list_over_and_gives_it_back() {
        let mut loads = ListLoads::default();
        loads.ready(ListStream::Own, 0.0);
        loads.sent(0.0);
        for (before, after) in [
            (ListStream::Own, ListStream::Room(1)),
            (ListStream::Room(1), ListStream::Room(2)),
            (ListStream::Room(2), ListStream::Own),
        ] {
            loads.ready(after, 10.0);
            assert!(due(&loads, 10.0));
            loads.sent(10.0);
            loads.lost(before, 20.0);
            assert!(!due(&loads, 1e9), "{after:?} has the list");
        }
        loads.lost(ListStream::Own, 30.0);
        assert!(due(&loads, 30.0));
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
