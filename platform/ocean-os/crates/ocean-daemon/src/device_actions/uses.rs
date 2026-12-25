//! How often an action was used, and whether the end of its last change is
//! known.
//!
//! One small file per machine and action beside the ledger, counted for every
//! room, every chat and the owner together. A change is written into it before
//! ssh starts and taken out when its end is known. One that was cut off stays
//! there, also through a crash of Ocean, and the next question shows it to the
//! person: their yes is what lets the action run again.

use std::{
    collections::HashMap,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard},
};

use chrono::{DateTime, NaiveDate, Utc};
use sha2::{Digest as _, Sha256};

use super::{
    execution::{ledger_sync_fault, sync_parent_directory},
    registry::DeviceActionSpec,
};

/// When the change started whose end nobody has seen, if there is one.
pub(super) type OpenSince = Option<DateTime<Utc>>;

/// The use file of one action, as saved.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Uses {
    /// The UTC day that `used` counts.
    day: NaiveDate,
    pub(super) used: u64,
    /// When the latest run ended.
    pub(super) last: Option<DateTime<Utc>>,
    pub(super) open_since: OpenSince,
}

/// What became of an attempt that was counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ran {
    No,
    Yes,
    /// Nobody saw the end of a change.
    Unknown,
}

/// The use file of one action, and the runs of it that are going on in this
/// Ocean. The count also serializes every change of the file.
#[derive(Clone)]
pub(super) struct Counter {
    file: PathBuf,
    running: Arc<Mutex<usize>>,
}

impl Counter {
    pub(super) fn of(state_dir: &Path, action: &DeviceActionSpec) -> Self {
        static RUNNING: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<usize>>>>> =
            LazyLock::new(Mutex::default);
        let name = Sha256::digest(action.grant_id());
        let file = state_dir.join(format!("device-use-{name:x}.json"));
        let running = lock(&RUNNING).entry(file.clone()).or_default().clone();
        Self { file, running }
    }

    /// The uses so far, or why the action may not run now. For the question to
    /// a person; [`Self::reserve`] looks again.
    pub(super) fn check(&self, action: &DeviceActionSpec) -> Result<Uses, &'static str> {
        self.checked(action, *lock(&self.running))
    }

    fn checked(&self, action: &DeviceActionSpec, running: usize) -> Result<Uses, &'static str> {
        let now = Utc::now();
        let uses = self
            .load(now.date_naive())
            .map_err(|_| "ledger_unreadable")?;
        if action.writes() && running > 0 {
            return Err("already_running");
        }
        if action.daily_cap().is_some_and(|cap| uses.used >= cap) {
            return Err("daily_cap_reached");
        }
        if let Some(minutes) = action.cooldown_minutes() {
            // A cut-off change may have run, so it is followed by a pause too.
            let last = uses.last.max(uses.open_since);
            let pause = chrono::Duration::minutes(minutes as i64);
            if running > 0 || last.is_some_and(|last| now < last + pause) {
                return Err("cooldown_active");
            }
        }
        Ok(uses)
    }

    /// Check the limits and count one use, durably, before anything is sent.
    /// `shown` is what the questions to the person said about a cut-off change:
    /// a yes to another state than the one of now does not count.
    pub(super) fn reserve(
        &self,
        action: &DeviceActionSpec,
        shown: &[OpenSince],
    ) -> Result<Running, &'static str> {
        let mut running = lock(&self.running);
        let mut uses = self.checked(action, *running)?;
        let earlier = uses.open_since;
        if action.writes() && earlier.is_some() && shown.iter().any(|shown| *shown != earlier) {
            return Err("earlier_run_unknown");
        }
        uses.used += 1;
        if action.writes() {
            uses.open_since = Some(Utc::now());
        }
        self.save(&uses).map_err(|_| "ledger_unwritable")?;
        *running += 1;
        drop(running);
        Ok(Running {
            counter: self.clone(),
            day: uses.day,
            change: action.writes().then_some(earlier),
        })
    }

    fn load(&self, today: NaiveDate) -> std::io::Result<Uses> {
        let mut uses: Uses = match std::fs::read(&self.file) {
            Ok(saved) => serde_json::from_slice(&saved)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Uses {
                day: today,
                used: 0,
                last: None,
                open_since: None,
            },
            Err(error) => return Err(error),
        };
        if uses.day != today {
            uses.day = today;
            uses.used = 0;
        }
        Ok(uses)
    }

    /// Replace the file whole, on stable storage.
    fn save(&self, uses: &Uses) -> std::io::Result<()> {
        let folder = self.file.parent().unwrap_or(Path::new("."));
        durable_directory(folder)?;
        let temporary = self.file.with_extension("tmp");
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(&serde_json::to_vec(uses)?)?;
        ledger_sync_fault("uses")?;
        file.sync_all()?;
        std::fs::rename(temporary, &self.file)?;
        sync_parent_directory(folder)
    }

    #[cfg(test)]
    pub(super) fn saved(&self) -> Uses {
        self.load(Utc::now().date_naive()).unwrap()
    }

    /// Pretend that the daily limit has room for one more.
    #[cfg(test)]
    pub(super) fn give_back_one(&self) {
        let mut uses = self.saved();
        uses.used -= 1;
        self.save(&uses).unwrap();
    }

    /// Move everything that is saved this far into the past.
    #[cfg(test)]
    pub(super) fn wait(&self, minutes: i64) {
        let pause = chrono::Duration::minutes(minutes);
        let mut uses = self.saved();
        uses.last = uses.last.map(|last| last - pause);
        uses.open_since = uses.open_since.map(|open| open - pause);
        self.save(&uses).unwrap();
    }
}

/// One counted run. While it lives, the action counts as running, also if the
/// tool call is dropped.
pub(super) struct Running {
    counter: Counter,
    /// The UTC day whose use it took.
    day: NaiveDate,
    /// For a change: the cut-off change before it, if there was one.
    change: Option<OpenSince>,
}

impl Running {
    /// Save how it ended. If that fails, the next question warns once too often.
    pub(super) fn settle(&self, ran: Ran) -> std::io::Result<()> {
        let _serialized = lock(&self.counter.running);
        let now = Utc::now();
        let mut uses = self.counter.load(now.date_naive())?;
        if ran == Ran::No {
            // The use is given back and no cooldown starts. What was unclear
            // before is still unclear.
            if uses.day == self.day {
                uses.used = uses.used.saturating_sub(1);
            }
            if let Some(earlier) = self.change {
                uses.open_since = earlier;
            }
        } else {
            uses.last = Some(now);
            if self.change.is_some() && ran == Ran::Yes {
                uses.open_since = None;
            }
        }
        self.counter.save(&uses)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        *lock(&self.counter.running) -= 1;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn durable_directory(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        durable_directory(parent)?;
        if !path.exists() {
            std::fs::create_dir(path)?;
        }
        // Also retry barriers for directories left by a failed creation.
        sync_parent_directory(parent)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_actions::{test_devices, DeviceRegistry};

    /// `status` reads and `restart` writes, at most twice a day.
    fn registry() -> DeviceRegistry {
        DeviceRegistry::parse(&format!(
            r#"{}
            [[devices.workbench.actions]]
            name = "restart"
            argv = ["restart", "--requester", "{{requester}}"]
            writes = true
            daily_cap = 2
            cooldown_minutes = 5
            "#,
            test_devices()
        ))
        .unwrap()
    }

    fn action<'a>(registry: &'a DeviceRegistry, name: &str) -> &'a DeviceActionSpec {
        registry
            .device("workbench")
            .and_then(|device| device.action(name))
            .unwrap()
    }

    #[test]
    fn a_cut_off_change_is_shown_until_a_person_has_said_yes_to_it() {
        let folder = tempfile::tempdir().unwrap();
        let registry = registry();
        let restart = action(&registry, "restart");
        let counter = Counter::of(folder.path(), restart);
        // Dropped without settling, as in a crash.
        drop(counter.reserve(restart, &[None]).unwrap());
        assert_eq!(counter.check(restart), Err("cooldown_active"));
        counter.wait(10);
        let cut_off = counter.check(restart).unwrap().open_since;
        assert!(cut_off.is_some());
        // A person who was not told, and one who was told of another run.
        let other = Some(Utc::now());
        for shown in [&[None][..], &[other], &[cut_off, None]] {
            let refused = counter.reserve(restart, shown).err();
            assert_eq!(refused, Some("earlier_run_unknown"));
        }
        // It did not run after all, so the earlier one is as unclear as before.
        let running = counter.reserve(restart, &[cut_off]).unwrap();
        running.settle(Ran::No).unwrap();
        drop(running);
        assert_eq!(counter.saved().open_since, cut_off);
        assert_eq!(counter.saved().used, 1);

        let running = counter.reserve(restart, &[cut_off]).unwrap();
        assert_ne!(counter.saved().open_since, cut_off);
        running.settle(Ran::Yes).unwrap();
        drop(running);
        assert_eq!(counter.saved().open_since, None);
        counter.wait(10);
        assert_eq!(counter.check(restart), Err("daily_cap_reached"));
    }

    #[test]
    fn only_a_change_without_a_known_end_stays_open() {
        let registry = registry();
        for (name, ran, open, used) in [
            ("restart", Ran::Yes, false, 1),
            ("restart", Ran::Unknown, true, 1),
            ("restart", Ran::No, false, 0),
            ("status", Ran::Yes, false, 1),
            ("status", Ran::No, false, 0),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let action = action(&registry, name);
            let counter = Counter::of(folder.path(), action);
            let running = counter.reserve(action, &[None]).unwrap();
            running.settle(ran).unwrap();
            let uses = counter.saved();
            assert_eq!(uses.open_since.is_some(), open, "{name} {ran:?}");
            assert_eq!(uses.last.is_some(), ran != Ran::No, "{name} {ran:?}");
            assert_eq!(uses.used, used, "{name} {ran:?}");
        }
    }

    #[test]
    fn a_read_runs_beside_itself_and_after_a_crash_and_a_change_does_not() {
        let folder = tempfile::tempdir().unwrap();
        let registry = registry();
        for (name, again) in [("status", None), ("restart", Some("already_running"))] {
            let action = action(&registry, name);
            let first = Counter::of(folder.path(), action);
            let _running = first.reserve(action, &[None]).unwrap();
            first.wait(10);
            // Another room asks for the same counter again.
            let second = Counter::of(folder.path(), action);
            assert_eq!(second.check(action).err(), again, "{name}");
            assert_eq!(second.reserve(action, &[None]).err(), again, "{name}");
        }
    }

    #[test]
    fn a_use_is_given_back_only_on_the_day_it_was_spent() {
        let registry = registry();
        let restart = action(&registry, "restart");
        for (days_ago, used) in [(0, 0), (1, 1)] {
            let folder = tempfile::tempdir().unwrap();
            let counter = Counter::of(folder.path(), restart);
            let mut running = counter.reserve(restart, &[None]).unwrap();
            running.day -= chrono::Duration::days(days_ago);
            running.settle(Ran::No).unwrap();
            assert_eq!(counter.saved().used, used);
        }
    }

    #[test]
    fn a_new_day_gives_new_uses_and_keeps_the_pause_and_the_open_change() {
        let folder = tempfile::tempdir().unwrap();
        let registry = registry();
        let restart = action(&registry, "restart");
        let counter = Counter::of(folder.path(), restart);
        let yesterday = Uses {
            day: Utc::now().date_naive() - chrono::Duration::days(1),
            used: 2,
            last: Some(Utc::now()),
            open_since: Some(Utc::now()),
        };
        counter.save(&yesterday).unwrap();
        assert_eq!(counter.check(restart), Err("cooldown_active"));
        counter.wait(10);
        let today = counter.check(restart).unwrap();
        assert_eq!(today.used, 0);
        assert!(today.open_since.is_some());
    }

    #[test]
    fn counts_that_cannot_be_read_allow_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let registry = registry();
        let restart = action(&registry, "restart");
        let counter = Counter::of(folder.path(), restart);
        for broken in ["", "{", "{}"] {
            std::fs::write(&counter.file, broken).unwrap();
            assert_eq!(counter.check(restart), Err("ledger_unreadable"));
            let refused = counter.reserve(restart, &[None]).err();
            assert_eq!(refused, Some("ledger_unreadable"));
        }
    }
}
