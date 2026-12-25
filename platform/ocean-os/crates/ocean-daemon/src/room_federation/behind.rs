//! What keeps a shared room from going on, how long it waits before it tries
//! again, and which rooms are behind because of it.

use std::{
    collections::{BTreeMap, HashSet},
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use chrono::{DateTime, Utc};
use ocean_core::RoomKey;
use serde::{Deserialize, Serialize};

pub(super) const LONGEST_WAIT: Duration = Duration::from_secs(5 * 60);

/// Why a room cannot go on. None of these is a reason to skip a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Trouble {
    RelayNotConfigured,
    RelayUnreachable,
    RosterUnavailable,
    /// The relay sent what does not belong here: a row of another room, a number
    /// that goes back, or an event that nobody knows.
    UnexpectedEvent,
    LocalDatabase,
}

/// A shared room that does not have its newest messages, as `/health` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RoomBehind {
    room: RoomKey,
    reason: Trouble,
    since: DateTime<Utc>,
}

#[derive(Default)]
pub(super) struct RoomsBehind(Mutex<BTreeMap<String, RoomBehind>>);

impl RoomsBehind {
    fn rooms(&self) -> MutexGuard<'_, BTreeMap<String, RoomBehind>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn add(&self, room: &RoomKey, reason: Trouble) {
        self.rooms()
            .entry(room.to_string())
            .and_modify(|behind| behind.reason = reason)
            .or_insert_with(|| RoomBehind {
                room: room.clone(),
                reason,
                since: Utc::now(),
            });
    }

    pub(super) fn remove(&self, room: &RoomKey) {
        self.rooms().remove(room.as_str());
    }

    pub(super) fn list(&self) -> Vec<RoomBehind> {
        self.rooms().values().cloned().collect()
    }
}

/// The tries of one room to connect again.
pub(super) struct Retries {
    salt: u64,
    failed: u32,
    told: HashSet<Trouble>,
}

/// What follows the end of a connection.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Retry {
    pub(super) wait: Duration,
    /// The log has not heard of this trouble since the room last went on.
    pub(super) news: bool,
}

impl Retries {
    pub(super) fn new(salt: u64) -> Self {
        Self {
            salt,
            failed: 0,
            told: HashSet::new(),
        }
    }

    /// `went_on` says that the last connection was of use. Without that the wait
    /// grows, also when the relay answers each time and the room fails behind it.
    pub(super) fn next(&mut self, trouble: Option<Trouble>, went_on: bool) -> Retry {
        if went_on {
            self.failed = 0;
            self.told.clear();
        }
        self.failed = self.failed.saturating_add(1);
        Retry {
            wait: reconnect_delay(self.failed, self.salt),
            news: trouble.is_some_and(|trouble| self.told.insert(trouble)),
        }
    }
}

pub(super) fn reconnect_delay(attempt: u32, salt: u64) -> Duration {
    let base_ms = 1_000u64
        .saturating_mul(1u64 << attempt.min(9))
        .min(LONGEST_WAIT.as_millis() as u64);
    // Deterministic ±20% jitter: stable per generation/attempt and testable.
    let bucket = salt
        .wrapping_mul(6364136223846793005)
        .wrapping_add(attempt as u64)
        % 41;
    let percent = 80 + bucket;
    Duration::from_millis(base_ms.saturating_mul(percent) / 100).min(LONGEST_WAIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_grows_to_five_minutes_until_the_room_goes_on() {
        for salt in 0..50 {
            let mut retries = Retries::new(salt);
            let mut wait = || {
                let trouble = Some(Trouble::RosterUnavailable);
                retries.next(trouble, false).wait
            };
            let waits: Vec<Duration> = (0..20).map(|_| wait()).collect();
            assert!(waits[0] <= Duration::from_millis(2_400), "{waits:?}");
            assert!(waits[..8].windows(2).all(|pair| pair[0] < pair[1]));
            for wait in &waits[9..] {
                assert!((Duration::from_secs(240)..=LONGEST_WAIT).contains(wait));
            }

            assert_eq!(retries.next(None, true).wait, waits[0]);
            let trouble = Some(Trouble::RosterUnavailable);
            assert_eq!(retries.next(trouble, false).wait, waits[1]);
        }
    }

    #[test]
    fn the_log_hears_of_each_trouble_once_until_the_room_goes_on() {
        let (relay, roster) = (Trouble::RelayUnreachable, Trouble::RosterUnavailable);
        let mut retries = Retries::new(7);
        let mut news = |trouble, went_on| retries.next(trouble, went_on).news;
        assert!(news(Some(relay), false));
        assert!(!news(Some(relay), false));
        assert!(news(Some(roster), false));
        assert!(!news(Some(relay), false));
        assert!(!news(None, true));
        assert!(news(Some(relay), false));
    }

    #[test]
    fn a_room_is_listed_once_with_its_newest_reason_and_its_first_time() {
        let behind = RoomsBehind::default();
        let (a, b) = (RoomKey::new("a"), RoomKey::new("b"));
        behind.add(&b, Trouble::RelayUnreachable);
        behind.add(&a, Trouble::RelayUnreachable);
        let since = behind.list()[0].since;
        behind.add(&a, Trouble::LocalDatabase);

        let list = behind.list();
        assert_eq!(list.len(), 2);
        assert_eq!((&list[0].room, list[0].since), (&a, since));
        assert_eq!(
            serde_json::to_value(&list[0]).unwrap()["reason"],
            "local_database"
        );
        behind.remove(&a);
        assert_eq!(behind.list(), [list[1].clone()]);
    }
}
