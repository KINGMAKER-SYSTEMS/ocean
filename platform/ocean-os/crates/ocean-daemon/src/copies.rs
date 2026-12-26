//! Copies of this Ocean's data: one every 15 minutes while the daemon runs, and
//! one on request (`ocean-daemon --copy-now`). `ocean_store::snapshot` makes
//! them and `ocean_store::places` lists what belongs in them. This file says what
//! stays out and when it is time.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use ocean_agent::config_dir_from_env;
use ocean_spawn::folder::{look_in_time, NoAnswer};
use ocean_store::places::Places;
use ocean_store::snapshot::{self, Copies, Round};
use tokio::task::{spawn_blocking, JoinHandle};
use tokio_util::sync::CancellationToken;

const INTERVAL: Duration = Duration::from_secs(15 * 60);
/// Off the startup critical path.
const FIRST_DELAY: Duration = Duration::from_secs(10);

/// A part of a round that can fail, and its code in `GET /health`.
struct Part {
    code: &'static str,
    failed: AtomicBool,
}

static COPY: Part = Part {
    code: "copy-failed",
    failed: AtomicBool::new(false),
};
static SECOND_DISK: Part = Part {
    code: "second-disk-failed",
    failed: AtomicBool::new(false),
};

impl Part {
    /// Logs a failure. Its code stays in [`problems`] until the part works again.
    fn report<T>(&self, result: Result<T>) {
        if let Err(error) = &result {
            tracing::warn!("{}: {error:#}", self.code);
        }
        self.failed.store(result.is_err(), Relaxed);
    }
}

/// What failed in the last round, as codes without paths.
pub(crate) fn problems() -> Vec<String> {
    [&COPY, &SECOND_DISK]
        .into_iter()
        .filter(|part| part.failed.load(Relaxed))
        .map(|part| part.code.to_owned())
        .collect()
}

/// Makes a copy every 15 minutes until `stop`, and one a day in `second_disk`.
pub(crate) async fn run(second_disk: Option<PathBuf>, stop: CancellationToken) {
    let copies = match open() {
        Ok(copies) => copies,
        Err(error) => return COPY.report::<()>(Err(error)),
    };
    let mut delay = first_delay(copies.since_last_check());
    let copies = Arc::new(Mutex::new(copies));
    let mut writer = None;
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
        writer = round(&copies, second_disk.as_deref(), writer, &stop).await;
        delay = INTERVAL;
    }
}

type SharedCopies = Arc<Mutex<Copies>>;

fn lock(copies: &SharedCopies) -> MutexGuard<'_, Copies> {
    copies.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reports a second disk that does not answer.
async fn answers(second_disk: &Path) -> Result<(), NoAnswer> {
    let look = look_in_time(second_disk).await;
    look.map(drop).inspect_err(|silent| {
        let error = anyhow::Error::from(*silent).context(second_disk.display().to_string());
        SECOND_DISK.report::<()>(Err(error));
    })
}

/// Makes a copy, and begins to write the file of the day to the second disk. Returns who
/// does that: it can take long, and for ever when that disk stops answering. `writer` is
/// the one of the round before.
async fn round(
    copies: &SharedCopies,
    second_disk: Option<&Path>,
    writer: Option<JoinHandle<()>>,
    stop: &CancellationToken,
) -> Option<JoinHandle<()>> {
    if let Some(writer) = writer.filter(|writer| !writer.is_finished()) {
        // Nobody else may touch the copies meanwhile.
        if let Err(silent) = answers(second_disk?).await {
            COPY.report::<()>(Err(anyhow!("a copy waits for the second disk: {silent}")));
        }
        return Some(writer);
    }
    let (own, stopped) = (Arc::clone(copies), stop.clone());
    let worker = spawn_blocking(move || make_copy(&mut lock(&own), &stopped));
    if let Err(error) = worker.await {
        COPY.report::<()>(Err(error.into()));
    }
    let folder = second_disk?;
    let is_due = !stop.is_cancelled() && lock(copies).has_work_for(folder);
    if is_due && answers(folder).await.is_err() {
        return None;
    }
    let (own, stopped, folder) = (Arc::clone(copies), stop.clone(), folder.to_owned());
    Some(spawn_blocking(move || {
        let written = lock(&own).to_second_disk(&folder, &|| stopped.is_cancelled());
        if !stopped.is_cancelled() {
            SECOND_DISK.report(written);
        }
    }))
}

/// A daemon that starts again and again must not make more copies than another:
/// all of them are kept for two hours.
fn first_delay(since_last_check: Option<Duration>) -> Duration {
    let since = since_last_check.unwrap_or(INTERVAL);
    INTERVAL.saturating_sub(since).max(FIRST_DELAY)
}

fn make_copy(copies: &mut Copies, stop: &CancellationToken) {
    let stopped = || stop.is_cancelled();
    if enough_for_now(copies.since_newest(), crate::storage::disk_is_low()) {
        return;
    }
    let copy = copies.round(false, &stopped).and_then(complete);
    if !stopped() {
        COPY.report(copy);
    }
}

/// On a disk that is almost full, one copy a day has to do.
fn enough_for_now(since_newest: Option<Duration>, disk_is_low: bool) -> bool {
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    disk_is_low && since_newest.is_some_and(|since| since < DAY)
}

/// A copy that misses something counts as failed. `last-check` names all of it.
fn complete(round: Round) -> Result<()> {
    match &round.problems[..] {
        [] => Ok(()),
        [problem] => bail!("{problem}"),
        [problem, others @ ..] => bail!("{problem} (and {} more)", others.len()),
    }
}

/// True when the daemon was started as `ocean-daemon --copy-now`.
pub(crate) fn requested(mut args: impl Iterator<Item = OsString>) -> bool {
    matches!(args.next(), Some(arg) if arg == "--copy-now")
}

/// Copies everything, the large databases too, and prints where the copy is. A
/// daemon may run meanwhile.
pub(crate) fn copy_now() -> Result<()> {
    let round = open()?.round(true, &|| false)?;
    let copy = round.copy.as_ref().context("there is nothing to copy")?;
    println!("{}", copy.display());
    complete(round)
}

/// Makes this process the only one on the data, until it ends. Stops the start,
/// before anything is written, on data from a newer Ocean and in the middle of a
/// restore.
pub(crate) fn claim_data() -> Result<()> {
    let config = config_dir_from_env();
    let places = places().ok();
    let restored = || {
        let copies = places.as_ref().map(|places| places.copies.as_path());
        copies.map_or(Ok(()), snapshot::refuse_unfinished_restore)
    };
    // Before the lock, which makes a folder that a restore would have to move, and
    // after it, because a restore that runs has the lock first.
    restored()?;
    // Deliberately retain the descriptor even on an early main error. The OS
    // releases it at process exit, never before Tokio workers have stopped.
    std::mem::forget(ocean_store::places::lock_data(&config)?);
    restored()?;
    for (database, supported) in [
        (
            crate::persistent_rooms::room_db_path(),
            ocean_store::SCHEMA_VERSION,
        ),
        (
            config.join("memory.sqlite"),
            ocean_agent::MEMORY_SCHEMA_VERSION,
        ),
        (
            crate::titles_db_path(),
            ocean_longhouse::escrow::SCHEMA_VERSION,
        ),
    ] {
        ocean_store::refuse_newer(&database, supported)?;
    }
    Ok(())
}

pub(crate) fn places() -> Result<Places> {
    let state = ocean_providers::default_state_dir().context("there is no state folder")?;
    Places::new(&config_dir_from_env(), &state)
}

fn open() -> Result<Copies> {
    let places = places()?;
    Ok(Copies::new(places.copies, places.items, can_hold_a_key))
}

/// Files and folders of an agent that stay out of the copies. The address of a
/// remote in `.git` can hold a token. Not asked about chats: their folders are
/// named after projects, and one of those can be called `shop.env`.
fn can_hold_a_key(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    ocean_core::private_files::is_private_path(path)
        || name.to_ascii_lowercase().ends_with(".env")
        || name == ".git"
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_agent::dead_disk::DeadDisk;
    use std::fs;

    #[test]
    fn a_restart_does_not_bring_the_next_copy_forward() {
        let minutes = |n: u64| Duration::from_secs(n * 60);
        assert_eq!(first_delay(None), FIRST_DELAY);
        assert_eq!(first_delay(Some(minutes(2))), minutes(13));
        assert_eq!(first_delay(Some(minutes(15))), FIRST_DELAY);
        assert_eq!(first_delay(Some(minutes(600))), FIRST_DELAY);
    }

    /// Not when it says nothing before a file is written there, and not when it stops
    /// answering in the middle.
    #[tokio::test(start_paused = true)]
    async fn a_dead_second_disk_does_not_end_the_copies() {
        let home = tempfile::tempdir().unwrap();
        let (config, disk) = (home.path().join("config"), home.path().join("dead-second"));
        fs::create_dir(&config).unwrap();
        fs::create_dir(&disk).unwrap();
        fs::write(config.join("ocean.toml"), "").unwrap();
        let places = Places::new(&config, &home.path().join("state")).unwrap();
        let folder = places.copies.clone();
        let copies = Copies::new(places.copies, places.items, can_hold_a_key);
        let copies = Arc::new(Mutex::new(copies));
        let made = || lock(&copies).since_newest().is_some();
        let silence = DeadDisk::with("/dead-second");
        let stop = CancellationToken::new();

        let next = |writer| round(&copies, Some(&disk), writer, &stop);
        assert!(next(None).await.is_none());
        assert!(made());
        let failed = |part: &Part| part.failed.load(Relaxed);
        assert!(failed(&SECOND_DISK) && !failed(&COPY));

        fs::remove_dir_all(&folder).unwrap();
        let writer = next(Some(tokio::spawn(std::future::pending()))).await;
        assert!(writer.is_some() && !made());
        assert!(failed(&SECOND_DISK) && failed(&COPY));
        writer.unwrap().abort();
        drop(silence);
        round(&copies, None, None, &stop).await;
        assert!(made() && !failed(&COPY));
        SECOND_DISK.report(Ok(()));
    }

    #[test]
    fn an_almost_full_disk_gets_one_copy_a_day() {
        let hours = |n: u64| Some(Duration::from_secs(n * 60 * 60));
        assert!(enough_for_now(hours(23), true));
        assert!(!enough_for_now(hours(24), true));
        assert!(!enough_for_now(None, true), "there is none");
        assert!(!enough_for_now(hours(1), false));
    }

    #[test]
    fn the_claim_on_the_data_survives_runtime_teardown() {
        const CHILD: &str = "OCEAN_TEST_CLAIM";
        let lock = ocean_store::places::lock_data;
        if std::env::var_os(CHILD).is_some() {
            claim_data().unwrap();
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.spawn_blocking(move || {
                if lock(&config_dir_from_env()).is_ok() {
                    std::process::exit(1);
                }
            });
            drop(runtime);
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "copies::tests::the_claim_on_the_data_survives_runtime_teardown",
            ])
            .env(CHILD, "1")
            .env("OCEAN_CONFIG_DIR", home.path())
            .env("XDG_STATE_HOME", home.path().join("state"))
            .status()
            .unwrap();
        assert!(child.success());
        lock(home.path()).unwrap();
    }

    #[test]
    fn files_that_can_hold_a_key_stay_out() {
        let left_out = |name: &str| can_hold_a_key(&Path::new("agents/scout").join(name));
        for name in [
            ".env",
            "tools.env",
            "Prod.ENV",
            "auth.json",
            "id.pem",
            ".git",
        ] {
            assert!(left_out(name), "{name}");
        }
        for name in ["agent.toml", "environment.md", ".gitignore", ".env.example"] {
            assert!(!left_out(name), "{name}");
        }
    }
}
