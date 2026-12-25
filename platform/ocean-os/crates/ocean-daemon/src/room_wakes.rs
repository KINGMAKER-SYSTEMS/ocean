//! Hints that a room has changed, for whoever shows it or works for it.
//!
//! A hint is never the truth: it goes out after the change is saved, and whoever gets
//! one reads the database. So a missed hint costs one read more and loses nothing.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use ocean_core::{RoomKey, RoomMessage};
use tokio::sync::{broadcast, watch};

/// How many hints wait for a watcher before the oldest are dropped.
const WAITING_HINTS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RoomHint {
    /// The number of a message that was saved.
    Message(u64),
    /// Who may do what, what is still unsent, or the work of an agent.
    Access,
    /// How far this Ocean's owner has read.
    Cursor,
}

/// The watcher was too slow for some hints and has to look at everything.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MissedHints;

#[derive(Clone, Default)]
pub(crate) struct RoomWakes(Arc<Shared>);

#[derive(Default)]
struct Shared {
    hinted: Mutex<Hinted>,
    /// How many changes there have been since the start.
    changes: watch::Sender<u64>,
}

#[derive(Default)]
struct Hinted {
    /// Only the rooms that somebody watches.
    watched: HashMap<RoomKey, Watched>,
    last_changes: HashMap<RoomKey, LastChanges>,
}

/// Which change was the last one of a room.
#[derive(Default)]
struct LastChanges {
    any: u64,
    message: u64,
}

struct Watched {
    hints: broadcast::Sender<RoomHint>,
    watchers: usize,
}

impl RoomWakes {
    pub(crate) fn message(&self, room: &RoomKey, message: &RoomMessage) {
        self.publish(room, Some(RoomHint::Message(message.seq)));
    }

    pub(crate) fn access(&self, room: &RoomKey) {
        self.publish(room, Some(RoomHint::Access));
    }

    pub(crate) fn cursor(&self, room: &RoomKey) {
        self.publish(room, Some(RoomHint::Cursor));
    }

    /// Something that only a list of rooms shows, such as the name.
    pub(crate) fn listing(&self, room: &RoomKey) {
        self.publish(room, None);
    }

    /// Hints of one room from now on. Read the room after this, not before.
    pub(crate) fn watch(&self, room: &RoomKey) -> RoomWatcher {
        let mut hinted = self.hinted();
        let watched = hinted
            .watched
            .entry(room.clone())
            .or_insert_with(|| Watched {
                hints: broadcast::channel(WAITING_HINTS).0,
                watchers: 0,
            });
        watched.watchers += 1;
        RoomWatcher {
            hints: watched.hints.subscribe(),
            wakes: self.clone(),
            room: room.clone(),
        }
    }

    /// Which rooms change from now on. Read the rooms after this, not before.
    pub(crate) fn changes(&self) -> RoomChanges {
        self.changes_by(|last| last.any)
    }

    /// Like `changes`, but only the rooms that got a message.
    pub(crate) fn messages(&self) -> RoomChanges {
        self.changes_by(|last| last.message)
    }

    fn changes_by(&self, last: fn(&LastChanges) -> u64) -> RoomChanges {
        let mut count = self.0.changes.subscribe();
        let seen = *count.borrow_and_update();
        RoomChanges {
            last,
            seen,
            count,
            wakes: self.clone(),
        }
    }

    fn publish(&self, room: &RoomKey, hint: Option<RoomHint>) {
        let mut hinted = self.hinted();
        let number = *self.0.changes.borrow() + 1;
        let last = hinted.last_changes.entry(room.clone()).or_default();
        last.any = number;
        if matches!(hint, Some(RoomHint::Message(_))) {
            last.message = number;
        }
        if let (Some(hint), Some(watched)) = (hint, hinted.watched.get(room)) {
            let _ = watched.hints.send(hint);
        }
        self.0.changes.send_replace(number);
    }

    fn hinted(&self) -> MutexGuard<'_, Hinted> {
        self.0.hinted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn watch_only(&self, room: &RoomKey, wanted: fn(&RoomHint) -> bool) -> OnlyHints {
        OnlyHints {
            watcher: self.watch(room),
            wanted,
        }
    }

    #[cfg(test)]
    pub(crate) fn watchers(&self, room: &RoomKey) -> usize {
        self.hinted()
            .watched
            .get(room)
            .map_or(0, |watched| watched.watchers)
    }
}

pub(crate) struct RoomWatcher {
    hints: broadcast::Receiver<RoomHint>,
    wakes: RoomWakes,
    room: RoomKey,
}

impl RoomWatcher {
    pub(crate) async fn next(&mut self) -> Result<RoomHint, MissedHints> {
        self.hints.recv().await.map_err(|_| MissedHints)
    }

    /// A hint that is already there.
    pub(crate) fn waiting(&mut self) -> Option<Result<RoomHint, MissedHints>> {
        match self.hints.try_recv() {
            Ok(hint) => Some(Ok(hint)),
            Err(broadcast::error::TryRecvError::Lagged(_)) => Some(Err(MissedHints)),
            Err(_) => None,
        }
    }
}

impl Drop for RoomWatcher {
    fn drop(&mut self) {
        // Joining and leaving both happen under this lock, so nobody can join a
        // room that is being taken off the list.
        let mut hinted = self.wakes.hinted();
        if let Some(watched) = hinted.watched.get_mut(&self.room) {
            watched.watchers -= 1;
            if watched.watchers == 0 {
                hinted.watched.remove(&self.room);
            }
        }
    }
}

/// The hints of one kind, for a test that counts them.
#[cfg(test)]
pub(crate) struct OnlyHints {
    watcher: RoomWatcher,
    wanted: fn(&RoomHint) -> bool,
}

#[cfg(test)]
impl OnlyHints {
    pub(crate) async fn next(&mut self) -> RoomHint {
        loop {
            let hint = self.watcher.next().await.expect("no hint is missed");
            if (self.wanted)(&hint) {
                return hint;
            }
        }
    }

    pub(crate) fn waiting(&mut self) -> Option<RoomHint> {
        std::iter::from_fn(|| self.watcher.waiting())
            .map(|hint| hint.expect("no hint is missed"))
            .find(self.wanted)
    }
}

pub(crate) struct RoomChanges {
    last: fn(&LastChanges) -> u64,
    seen: u64,
    count: watch::Receiver<u64>,
    wakes: RoomWakes,
}

impl RoomChanges {
    /// Waits until at least one room has changed and names each room once, however
    /// often it has changed since the last call. It cannot fall behind.
    pub(crate) async fn next(&mut self) -> Vec<RoomKey> {
        loop {
            self.count
                .changed()
                .await
                .expect("`wakes` holds the sender of the count");
            let changed = self.changed();
            if !changed.is_empty() {
                return changed;
            }
        }
    }

    fn changed(&mut self) -> Vec<RoomKey> {
        let hinted = self.wakes.hinted();
        let seen = std::mem::replace(&mut self.seen, *self.count.borrow_and_update());
        let mut changed: Vec<_> = hinted
            .last_changes
            .iter()
            .map(|(room, last)| ((self.last)(last), room))
            .filter(|(number, _)| *number > seen)
            .collect();
        changed.sort_unstable_by_key(|(number, _)| *number);
        changed.into_iter().map(|(_, room)| room.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(seq: u64) -> RoomHint {
        RoomHint::Message(seq)
    }

    #[tokio::test]
    async fn a_hint_reaches_the_watchers_of_its_room_and_nobody_else() {
        let wakes = RoomWakes::default();
        let (busy, quiet) = (RoomKey::new("busy"), RoomKey::new("quiet"));
        let mut watcher = wakes.watch(&busy);
        let mut others: Vec<_> = (0..200).map(|_| wakes.watch(&quiet)).collect();

        for seq in 0..1_000 {
            wakes.publish(&busy, Some(message(seq)));
        }
        wakes.access(&quiet);

        // Far more than fit: the watcher learns that it missed some, then the newest.
        assert_eq!(watcher.next().await, Err(MissedHints));
        let mut last = None;
        while let Some(hint) = watcher.waiting() {
            last = Some(hint.unwrap());
        }
        assert_eq!(last, Some(message(999)));
        for other in &mut others {
            assert_eq!(other.waiting(), Some(Ok(RoomHint::Access)));
            assert_eq!(other.waiting(), None);
        }
    }

    #[test]
    fn a_room_is_forgotten_with_its_last_watcher_and_never_under_one_that_joins() {
        let wakes = RoomWakes::default();
        let room = RoomKey::new("floor");
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for seq in 0..500 {
                        let mut watcher = wakes.watch(&room);
                        wakes.publish(&room, Some(message(seq)));
                        assert!(watcher.waiting().is_some(), "a joined watcher is reached");
                    }
                });
            }
        });
        assert_eq!(wakes.watchers(&room), 0);
        assert!(wakes.hinted().watched.is_empty());
    }

    #[tokio::test]
    async fn changes_name_each_room_once_and_miss_none() {
        let wakes = RoomWakes::default();
        let (a, b, c) = (RoomKey::new("a"), RoomKey::new("b"), RoomKey::new("c"));
        wakes.listing(&c);
        let mut changes = wakes.changes();

        for seq in 0..10_000 {
            wakes.publish(&a, Some(message(seq)));
        }
        wakes.listing(&b);
        assert_eq!(changes.next().await, [a.clone(), b]);

        wakes.cursor(&a);
        assert_eq!(changes.next().await, [a]);
        let nothing =
            tokio::time::timeout(std::time::Duration::from_millis(20), changes.next()).await;
        assert!(nothing.is_err(), "nothing has changed since");
    }

    #[tokio::test(start_paused = true)]
    async fn who_waits_for_messages_is_not_woken_by_anything_else() {
        let wakes = RoomWakes::default();
        let (quiet, busy) = (RoomKey::new("quiet"), RoomKey::new("busy"));
        wakes.publish(&quiet, Some(message(1)));
        let mut messages = wakes.messages();
        wakes.access(&quiet);
        wakes.cursor(&quiet);
        wakes.listing(&quiet);
        let nothing =
            tokio::time::timeout(std::time::Duration::from_secs(1), messages.next()).await;
        assert!(nothing.is_err(), "nobody has said anything");

        wakes.publish(&busy, Some(message(1)));
        wakes.access(&busy);
        wakes.access(&quiet);
        assert_eq!(messages.next().await, [busy]);
    }
}
