//! Keeps everything that Ocean deletes by itself below one limit together, and knows
//! what the last look at the disk found.
//!
//! `ocean_store::storage` says what the parts are and which of them the limit counts.
//! Each part has its own rule for what is too old, which others apply. When all of
//! them together need more than the limit, this module shortens that time for all of
//! them, step by step, so the oldest goes first. It only calls the clean-up of each
//! part, which knows what it may never delete: the newest copy, what a chat changed in
//! the last day, a job that runs or that its chat has not read, and any file that
//! Ocean did not make.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Utc};
use ocean_runtime::undo::UndoStore;
use ocean_store::places::{self, Places};
use ocean_store::snapshot;
use ocean_store::storage::{self, Part, Space, BUILD, LOW_DISK, PROGRAMS, TARGETS};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::jobs::Jobs;

const EVERY: Duration = Duration::from_secs(60 * 60);
/// Off the startup critical path, and after the first copy.
const FIRST_LOOK: Duration = Duration::from_secs(20);
/// The break after each folder, so that a look at a large Ocean takes nothing away
/// from its turns.
const BREAK: Duration = Duration::from_millis(1);

const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

const AGES: [Duration; 5] = [
    Duration::from_secs(7 * DAY.as_secs()),
    Duration::from_secs(3 * DAY.as_secs()),
    DAY,
    Duration::from_secs(6 * HOUR.as_secs()),
    HOUR,
];

/// What a look at the disk found, as `GET /v1/status` gives it.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Found {
    measured_at: DateTime<Utc>,
    /// `None` when `[storage]` in `ocean.toml` is broken.
    limit_bytes: Option<u64>,
    /// What counts towards the limit.
    limited_bytes: u64,
    free_bytes: Option<u64>,
    parts: Vec<Space>,
}

impl Found {
    fn bytes(&self, part: Part) -> u64 {
        let space = self.parts.iter().find(|space| space.part == part);
        space.map_or(0, |space| space.bytes)
    }
}

struct Report {
    last: Mutex<Option<Found>>,
    disk_is_low: AtomicBool,
    over_the_limit: AtomicBool,
}

impl Report {
    const fn new() -> Self {
        Self {
            last: Mutex::new(None),
            disk_is_low: AtomicBool::new(false),
            over_the_limit: AtomicBool::new(false),
        }
    }

    fn problems(&self) -> Vec<&'static str> {
        [
            ("disk-low", &self.disk_is_low),
            ("storage-limit", &self.over_the_limit),
        ]
        .into_iter()
        .filter(|(_, there)| there.load(Relaxed))
        .map(|(code, _)| code)
        .collect()
    }

    fn free_space(&self, places: &Places) -> Option<u64> {
        let free = storage::free_space(places)
            .inspect_err(|error| tracing::warn!(%error, "the free disk space is not known"))
            .ok();
        let is_low = free.is_some_and(|free| free < LOW_DISK);
        self.disk_is_low.store(is_low, Relaxed);
        free
    }
}

static REPORT: Report = Report::new();

/// `None` until the first look has ended.
pub(crate) fn last() -> Option<Found> {
    let last = REPORT.last.lock();
    last.unwrap_or_else(PoisonError::into_inner).clone()
}

/// What is wrong, as codes without paths.
pub(crate) fn problems() -> Vec<&'static str> {
    REPORT.problems()
}

/// Whether only what has to be written should be.
pub(crate) fn disk_is_low() -> bool {
    if let Ok(places) = crate::copies::places() {
        REPORT.free_space(&places);
    }
    REPORT.disk_is_low.load(Relaxed)
}

/// Looks at the disk once an hour until `stop`.
pub(crate) async fn run(
    limit: Option<u64>,
    jobs: Arc<Jobs>,
    undo: Option<Arc<UndoStore>>,
    stop: CancellationToken,
) {
    let places = match crate::copies::places() {
        Ok(places) => Arc::new(places),
        Err(error) => return tracing::warn!(%error, "nobody looks at the disk space"),
    };
    let keeper = Keeper {
        places,
        home: std::env::var_os("HOME").map(PathBuf::from),
        limit,
        jobs,
        undo,
        stop: stop.clone(),
        report: &REPORT,
    };
    let mut delay = FIRST_LOOK;
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
        keeper.look().await;
        delay = EVERY;
    }
}

struct Keeper {
    places: Arc<Places>,
    home: Option<PathBuf>,
    limit: Option<u64>,
    jobs: Arc<Jobs>,
    undo: Option<Arc<UndoStore>>,
    stop: CancellationToken,
    report: &'static Report,
}

impl Keeper {
    async fn look(&self) {
        let Some(found) = self.measure().await else {
            return;
        };
        let Some(limit) = self.limit else { return };
        let before = found.limited_bytes;
        let mut used = before;
        if used > limit {
            let Some(now) = self.stay_below(limit).await else {
                return;
            };
            used = now;
            tracing::info!(
                before,
                used,
                limit,
                "deleted old data to stay below the limit"
            );
        }
        self.report.over_the_limit.store(used > limit, Relaxed);
    }

    /// Goes on only until the rest fits, and returns what it takes up. `None` when the
    /// daemon stops.
    async fn stay_below(&self, limit: u64) -> Option<u64> {
        // The updater makes it again, and nobody misses anything.
        let home = self.home.clone();
        let removed = blocking(move || Ok(home.map_or(Ok(()), |home| remove_build(&home))?));
        warn("build", removed.await);
        // A build that could not go now goes in a later look, so nothing else has to go
        // for it.
        let used = |found: &Found| found.limited_bytes - found.bytes(Part::Build);
        // What packing the undo record can free. That is possible once in a look, so it
        // comes last, and until then this counts as free. At first only what is too old
        // anyway.
        let mut unused = self.shorten_undo(Duration::MAX, limit).await.unwrap_or(0);
        let mut found = self.measure().await?;
        let mut ages = AGES.into_iter();
        while used(&found).saturating_sub(unused) > limit {
            let Some(age) = ages.next() else { break };
            self.make_room(age).await;
            if age >= DAY {
                unused = self.shorten_undo(age, limit).await.unwrap_or(unused);
            }
            found = self.measure().await?;
        }
        let Some(undo) = self.undo.as_ref().filter(|_| unused > 0) else {
            return Some(found.limited_bytes);
        };
        let packed = undo.pack().await.map_err(Into::into);
        let failed = packed.is_err();
        warn("undo record", packed);
        found = self.measure().await?;
        if failed {
            // It needs some room itself, so the other parts have to make it.
            for age in ages {
                if used(&found) <= limit {
                    break;
                }
                self.make_room(age).await;
                found = self.measure().await?;
            }
        }
        Some(found.limited_bytes)
    }

    /// Drops the names of undo data older than `age`, and returns how many bytes no
    /// longer have one.
    async fn shorten_undo(&self, age: Duration, limit: u64) -> Option<u64> {
        let unused = self.undo.as_ref()?.shorten(age).await;
        let unused = unused
            .inspect_err(|error| tracing::warn!(%error, "the undo record could not be shortened"))
            .ok()?;
        // For less than this, packing is not worth its work.
        Some(if unused > limit / 100 { unused } else { 0 })
    }

    /// `None` when the daemon stops.
    async fn measure(&self) -> Option<Found> {
        let (places, home) = (Arc::clone(&self.places), self.home.clone());
        let (stop, report, limit_bytes) = (self.stop.clone(), self.report, self.limit);
        let look = tokio::task::spawn_blocking(move || {
            let free_bytes = report.free_space(&places);
            let parts = storage::measure(&places, home.as_deref(), &mut || {
                std::thread::sleep(BREAK);
                !stop.is_cancelled()
            })?;
            let found = Found {
                measured_at: Utc::now(),
                limit_bytes,
                limited_bytes: storage::limited(&parts),
                free_bytes,
                parts,
            };
            let last = report.last.lock();
            *last.unwrap_or_else(PoisonError::into_inner) = Some(found.clone());
            Some(found)
        });
        look.await
            .inspect_err(|error| tracing::warn!(%error, "the look at the disk space failed"))
            .ok()?
    }

    /// Deletes what is older than `age` in every part but the undo record.
    async fn make_room(&self, age: Duration) {
        #[cfg(feature = "legacy-chromium")]
        {
            let files = self.places.state.join("browser-files");
            let removed = blocking(move || {
                ocean_browser::remove_files_before(&files, std::time::SystemTime::now() - age);
                Ok(())
            });
            warn("downloads", removed.await);
        }
        let config = self.places.config.clone();
        let results = move || {
            let older = ocean_runtime::artifacts::remove_artifacts_older_than;
            Ok(older(&config, age)?)
        };
        warn("tool results", blocking(results).await);
        let code = places::code_indexes(&self.places.state);
        let unused = move || {
            ocean_code::remove_unused(&code, age, None);
            Ok(())
        };
        warn("code indexes", blocking(unused).await);
        self.jobs.clean_up_read(age).await;
        let (places, stop) = (Arc::clone(&self.places), self.stop.clone());
        let cutoff = Utc::now() - age;
        let copies =
            move || snapshot::remove_before(&places.copies, cutoff, &|| stop.is_cancelled());
        warn("copies", blocking(copies).await);
    }
}

async fn blocking(work: impl FnOnce() -> Result<()> + Send + 'static) -> Result<()> {
    tokio::task::spawn_blocking(work).await?
}

/// The other parts can still make room.
fn warn(part: &str, result: Result<()>) {
    if let Err(error) = result {
        tracing::warn!(part, "old data could not be deleted: {error:#}");
    }
}

/// Deletes what Cargo made in the updater's own checkout, unless an update runs. Every
/// update builds in the same folders, and Cargo never deletes anything there.
fn remove_build(home: &Path) -> io::Result<()> {
    let build = home.join(BUILD);
    for (target, old) in TARGETS {
        let (target, old) = (build.join(target), build.join(old));
        // What a stopped daemon left of it.
        remove_folder(&old)?;
        if !storage::is_from_cargo(&target) {
            continue;
        }
        // As the updater takes it.
        let mut lock = UpdateLock {
            path: home.join(PROGRAMS).join("update/.lock"),
            held: false,
        };
        if move_build(&target, &old, &mut lock)? {
            // Deleting takes a while. The updater need not wait for that.
            drop(lock);
            remove_folder(&old)?;
        }
    }
    Ok(())
}

/// Keeps the updater from starting.
struct UpdateLock {
    path: PathBuf,
    held: bool,
}

enum Updater {
    /// An update runs.
    AtWork,
    /// None can start: this holds the lock, or there is no updater.
    KeptOut,
    /// A full disk has no room for the lock, so no update can take it either. One can as
    /// soon as something is deleted.
    NoRoom,
}

impl UpdateLock {
    fn take(&mut self) -> io::Result<Updater> {
        if self.held {
            return Ok(Updater::KeptOut);
        }
        match fs::create_dir(&self.path) {
            Ok(()) => self.held = true,
            Err(error) => match error.kind() {
                ErrorKind::AlreadyExists => return Ok(Updater::AtWork),
                ErrorKind::StorageFull => return Ok(Updater::NoRoom),
                ErrorKind::NotFound => {}
                _ => return Err(error),
            },
        }
        Ok(Updater::KeptOut)
    }
}

impl Drop for UpdateLock {
    fn drop(&mut self) {
        if self.held {
            warn("updater", fs::remove_dir(&self.path).map_err(Into::into));
        }
    }
}

/// Moves the build out of the updater's way. A full disk has no room for the lock, and
/// APFS none for a new name. There the first files go one by one until there is some.
/// False while an update runs.
fn move_build(target: &Path, old: &Path, lock: &mut UpdateLock) -> io::Result<bool> {
    let mut files = None;
    loop {
        match lock.take()? {
            Updater::AtWork => return Ok(false),
            Updater::NoRoom => {}
            Updater::KeptOut => match fs::rename(target, old) {
                Err(error) if error.kind() == ErrorKind::StorageFull => {}
                moved => return moved.map(|()| true),
            },
        }
        let files = match &mut files {
            Some(files) => files,
            None => files.insert(FilesBelow::of(target)?),
        };
        let file = files.next().unwrap_or(Err(ErrorKind::StorageFull.into()));
        fs::remove_file(file?)?;
    }
}

/// The files in the folders of a build, without those beside the folders: Cargo's tag is
/// there, and without it nobody deletes the rest. Links are not followed.
struct FilesBelow(Vec<fs::ReadDir>);

impl FilesBelow {
    fn of(build: &Path) -> io::Result<Self> {
        let mut folders = Vec::new();
        for entry in fs::read_dir(build)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                folders.push(fs::read_dir(entry.path())?);
            }
        }
        Ok(Self(folders))
    }

    /// The next entry, whose folder is opened if it is one.
    fn step(&mut self) -> io::Result<Option<PathBuf>> {
        let Some(entry) = self.0.last_mut().and_then(Iterator::next) else {
            self.0.pop();
            return Ok(None);
        };
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            self.0.push(fs::read_dir(entry.path())?);
            return Ok(None);
        }
        Ok(Some(entry.path()))
    }
}

impl Iterator for FilesBelow {
    type Item = io::Result<PathBuf>;

    fn next(&mut self) -> Option<Self::Item> {
        while !self.0.is_empty() {
            if let Some(file) = self.step().transpose() {
                return Some(file);
            }
        }
        None
    }
}

fn remove_folder(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(all(test, unix))]
mod tests;
