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
use ocean_store::places::Places;
use ocean_store::snapshot;
use ocean_store::storage::{self, Space, BUILD, LOW_DISK, PROGRAMS};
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

enum Step {
    /// The updater makes it again, and nobody misses anything.
    Build,
    OlderThan(Duration),
}

const STEPS: [Step; 6] = [
    Step::Build,
    Step::OlderThan(Duration::from_secs(7 * DAY.as_secs())),
    Step::OlderThan(Duration::from_secs(3 * DAY.as_secs())),
    Step::OlderThan(DAY),
    Step::OlderThan(Duration::from_secs(6 * HOUR.as_secs())),
    Step::OlderThan(HOUR),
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
        let Some(before) = self.measure().await else {
            return;
        };
        let Some(limit) = self.limit else { return };
        let mut used = before;
        if used > limit {
            let Some(now) = self.stay_below(limit, used).await else {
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
    async fn stay_below(&self, limit: u64, mut used: u64) -> Option<u64> {
        // What packing the undo record can free. That is possible once in a look, so it
        // comes last, and until then this counts as free.
        let mut unused = 0;
        let mut steps = STEPS.iter();
        while used.saturating_sub(unused) > limit {
            let Some(step) = steps.next() else { break };
            self.make_room(step).await;
            if let Some(now) = self.shorten_undo(step).await {
                // For less than this, packing is not worth its work.
                unused = if now > limit / 100 { now } else { 0 };
            }
            used = self.measure().await?;
        }
        let Some(undo) = self.undo.as_ref().filter(|_| unused > 0) else {
            return Some(used);
        };
        let packed = undo.pack().await.map_err(Into::into);
        let failed = packed.is_err();
        warn("undo record", packed);
        used = self.measure().await?;
        if failed {
            // It needs some room itself, so the other parts have to make it.
            for step in steps {
                if used <= limit {
                    break;
                }
                self.make_room(step).await;
                used = self.measure().await?;
            }
        }
        Some(used)
    }

    /// Drops the names of old undo data, and returns how many bytes no longer have one.
    /// `None` when `step` changes nothing about that.
    async fn shorten_undo(&self, step: &Step) -> Option<u64> {
        let age = match step {
            // Only what is too old anyway.
            Step::Build => Duration::MAX,
            Step::OlderThan(age) => *age,
        };
        let undo = self.undo.as_ref().filter(|_| age >= DAY)?;
        let unused = undo.shorten(age).await;
        unused
            .inspect_err(|error| tracing::warn!(%error, "the undo record could not be shortened"))
            .ok()
    }

    /// The bytes that count towards the limit. `None` when the daemon stops.
    async fn measure(&self) -> Option<u64> {
        let (places, home) = (Arc::clone(&self.places), self.home.clone());
        let (stop, report, limit_bytes) = (self.stop.clone(), self.report, self.limit);
        let look = tokio::task::spawn_blocking(move || {
            let free_bytes = report.free_space(&places);
            let parts = storage::measure(&places, home.as_deref(), &mut || {
                std::thread::sleep(BREAK);
                !stop.is_cancelled()
            })?;
            let limited_bytes = storage::limited(&parts);
            let last = report.last.lock();
            *last.unwrap_or_else(PoisonError::into_inner) = Some(Found {
                measured_at: Utc::now(),
                limit_bytes,
                limited_bytes,
                free_bytes,
                parts,
            });
            Some(limited_bytes)
        });
        look.await
            .inspect_err(|error| tracing::warn!(%error, "the look at the disk space failed"))
            .ok()?
    }

    /// In every part but the undo record.
    async fn make_room(&self, step: &Step) {
        let age = match step {
            Step::Build => {
                if let Some(home) = self.home.clone() {
                    warn("build", blocking(move || Ok(remove_build(&home)?)).await);
                }
                return;
            }
            Step::OlderThan(age) => *age,
        };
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
    // As the updater takes it.
    let lock = home.join(PROGRAMS).join("update/.lock");
    for (old, target) in [
        ("old-build-daemon", "src/platform/ocean-os/target"),
        ("old-build-web", "src/apps/ocean-surface/target"),
    ] {
        let (old, target) = (build.join(old), build.join(target));
        // What a stopped daemon left of it.
        remove_folder(&old)?;
        if !is_from_cargo(&target) {
            continue;
        }
        match fs::create_dir(&lock) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => return Ok(()),
            // The updater is gone and left its build.
            Err(error) if error.kind() == ErrorKind::NotFound => fs::rename(&target, &old)?,
            locked => {
                locked?;
                // Deleting takes a while. The updater need not wait for that.
                let moved = fs::rename(&target, &old);
                fs::remove_dir(&lock)?;
                moved?;
            }
        }
        remove_folder(&old)?;
    }
    Ok(())
}

fn is_from_cargo(target: &Path) -> bool {
    const TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55";
    let is_folder = target.symlink_metadata().is_ok_and(|meta| meta.is_dir());
    let tag = fs::read_to_string(target.join("CACHEDIR.TAG"));
    is_folder && tag.is_ok_and(|tag| tag.starts_with(TAG))
}

fn remove_folder(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(all(test, unix))]
mod tests;
