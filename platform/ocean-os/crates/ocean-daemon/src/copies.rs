//! Copies of this Ocean's data: one every 15 minutes while the daemon runs, and
//! one on request (`ocean-daemon --copy-now`). `ocean_store::snapshot` makes
//! them. This file says what belongs in them, where they go and when it is time.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use ocean_agent::config_dir_from_env;
use ocean_store::snapshot::{Copies, Kind, Round, Source, ROOMS_DATABASE};
use serde::Deserialize;
use sha2::{Digest, Sha256};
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

/// Makes a copy every 15 minutes until `stop`.
pub(crate) async fn run(stop: CancellationToken) {
    let copies = match open() {
        Ok(copies) => copies,
        Err(error) => return COPY.report::<()>(Err(error)),
    };
    let mut delay = first_delay(copies.since_last_check());
    let copies = Arc::new(Mutex::new(copies));
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
        let (copies, stop) = (Arc::clone(&copies), stop.clone());
        let worker = tokio::task::spawn_blocking(move || {
            round(
                &mut copies.lock().unwrap_or_else(PoisonError::into_inner),
                &stop,
            );
        });
        if let Err(error) = worker.await {
            COPY.report::<()>(Err(error.into()));
        }
        delay = INTERVAL;
    }
}

/// A daemon that starts again and again must not make more copies than another:
/// all of them are kept for two hours.
fn first_delay(since_last_check: Option<Duration>) -> Duration {
    let since = since_last_check.unwrap_or(INTERVAL);
    INTERVAL.saturating_sub(since).max(FIRST_DELAY)
}

fn round(copies: &mut Copies, stop: &CancellationToken) {
    let stopped = || stop.is_cancelled();
    let copy = copies.round(false, &stopped).and_then(complete);
    let second = second_disk(&config_dir_from_env()).and_then(|folder| {
        folder.map_or(Ok(None), |folder| copies.to_second_disk(&folder, &stopped))
    });
    if !stopped() {
        COPY.report(copy);
        SECOND_DISK.report(second);
    }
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

/// Stops the start on data from a newer Ocean, before anything is written.
pub(crate) fn refuse_newer_databases() -> Result<()> {
    let memory = config_dir_from_env().join("memory.sqlite");
    for (database, supported) in [
        (
            crate::persistent_rooms::room_db_path(),
            ocean_store::SCHEMA_VERSION,
        ),
        (memory, ocean_agent::MEMORY_SCHEMA_VERSION),
        (
            crate::titles_db_path(),
            ocean_longhouse::escrow::SCHEMA_VERSION,
        ),
    ] {
        ocean_store::refuse_newer(&database, supported)?;
    }
    Ok(())
}

/// The copies of this Ocean. Only what is listed here is copied: logins, keys,
/// environment files, extensions and the browser profile are not.
fn open() -> Result<Copies> {
    let data = config_dir_from_env();
    let state = crate::device_actions::state_dir().context("there is no state folder")?;
    let source = |name, path, kind| Source { name, path, kind };
    let in_data = |name, kind| source(name, data.join(name), kind);
    let sources = vec![
        in_data("sessions", Kind::Folder),
        source("agents", crate::agents_root(), Kind::FilteredFolder),
        in_data("artifacts", Kind::Folder),
        source(
            "room-attachments",
            crate::room_attachments::room_attachments_root(),
            Kind::Folder,
        ),
        source(
            ROOMS_DATABASE,
            crate::persistent_rooms::room_db_path(),
            Kind::Database,
        ),
        in_data("memory.sqlite", Kind::Database),
        source("titles.db", crate::titles_db_path(), Kind::Database),
        in_data("observatory.db", Kind::DailyDatabase),
        in_data("ocean.toml", Kind::File),
        in_data("projects.json", Kind::File),
        in_data("member.toml", Kind::File),
        in_data("devices.toml", Kind::File),
    ];
    Ok(Copies::new(folder(&state, &data)?, sources, can_hold_a_key))
}

/// Several daemons can share one state folder, so each data folder has its own
/// copies, in a folder that is named after its path.
fn folder(state: &Path, data: &Path) -> Result<PathBuf> {
    let data: PathBuf = std::path::absolute(data)?.components().collect();
    let name = data.file_name().unwrap_or_default().to_string_lossy();
    let hash = Sha256::digest(data.as_os_str().as_encoded_bytes());
    let hash = format!("{hash:x}");
    Ok(state.join("copies").join(format!("{name}-{}", &hash[..8])))
}

/// Files and folders of an agent that stay out of the copies. The address of a
/// remote in `.git` can hold a token. Not asked about chats: their folders are
/// named after projects, and one of those can be called `shop.env`.
fn can_hold_a_key(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    crate::filesystem::is_private_path(path)
        || name.to_ascii_lowercase().ends_with(".env")
        || name == ".git"
}

/// `second_disk` of `[copies]` in `ocean.toml`. Read apart from the rest, so that
/// a mistake here does not switch off the other settings.
fn second_disk(data: &Path) -> Result<Option<PathBuf>> {
    #[derive(Deserialize)]
    struct Settings {
        copies: Option<Section>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Section {
        second_disk: PathBuf,
    }

    let path = data.join("ocean.toml");
    let text = match std::fs::read_to_string(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        text => text.with_context(|| format!("reading {}", path.display()))?,
    };
    let settings: Settings =
        toml::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
    Ok(settings.copies.map(|section| section.second_disk))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restart_does_not_bring_the_next_copy_forward() {
        let minutes = |n: u64| Duration::from_secs(n * 60);
        assert_eq!(first_delay(None), FIRST_DELAY);
        assert_eq!(first_delay(Some(minutes(2))), minutes(13));
        assert_eq!(first_delay(Some(minutes(15))), FIRST_DELAY);
        assert_eq!(first_delay(Some(minutes(600))), FIRST_DELAY);
    }

    #[test]
    fn a_data_folder_has_its_own_copies_however_its_path_is_written() {
        let name = |data: &str| {
            let folder = folder(Path::new("/state"), Path::new(data)).unwrap();
            assert_eq!(folder.parent(), Some(Path::new("/state/copies")));
            folder.file_name().unwrap().to_str().unwrap().to_owned()
        };
        assert!(name("/home/ada/.config/ocean-rs").starts_with("ocean-rs-"));
        assert_eq!(name("/data/ocean"), name("/data//ocean/"));
        assert_ne!(name("/data/ocean"), name("/other/ocean"));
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

    #[test]
    fn the_second_disk_is_off_until_it_is_set() {
        let data = tempfile::tempdir().unwrap();
        assert_eq!(second_disk(data.path()).unwrap(), None);
        let read = |text: &str| {
            std::fs::write(data.path().join("ocean.toml"), text).unwrap();
            second_disk(data.path())
        };
        assert_eq!(read("[roles]\nfast = 'fake'").unwrap(), None);
        // A mistake in another table does not matter here.
        let text = "roles = 1\n[copies]\nsecond_disk = '/backup'";
        assert_eq!(read(text).unwrap(), Some(PathBuf::from("/backup")));
        for wrong in ["[copies]\nsecond_disc = '/backup'", "[copies]", "[copies"] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
    }
}
