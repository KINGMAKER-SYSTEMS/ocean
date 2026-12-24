//! Where one Ocean keeps its data, and which of it is copied and put back.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::snapshot::{Kind, Source, ROOMS_DATABASE};

/// The places of one Ocean, which its config folder and the environment name.
pub struct Places {
    /// The config folder.
    pub config: PathBuf,
    /// The state folder. Several Oceans can share it.
    pub state: PathBuf,
    /// The copies of this Ocean.
    pub copies: PathBuf,
    /// What a copy holds and a restore brings back. Logins, keys, environment
    /// files, extensions and the browser profile are not in it.
    pub items: Vec<Source>,
}

impl Places {
    pub fn new(config: &Path, state: &Path) -> Result<Self> {
        let source = |name, path, kind| Source { name, path, kind };
        let in_config = |name, kind| source(name, config.join(name), kind);
        let items = vec![
            in_config("sessions", Kind::Folder),
            source("agents", agents(config), Kind::FilteredFolder),
            in_config("artifacts", Kind::Folder),
            source("room-attachments", room_attachments(config), Kind::Folder),
            source(ROOMS_DATABASE, rooms_database(config), Kind::Database),
            in_config("memory.sqlite", Kind::Database),
            source("titles.db", titles_database(config), Kind::Database),
            in_config("observatory.db", Kind::DailyDatabase),
            in_config("ocean.toml", Kind::File),
            in_config("projects.json", Kind::File),
            in_config("member.toml", Kind::File),
            in_config("devices.toml", Kind::File),
        ];
        Ok(Self {
            config: config.to_owned(),
            state: state.to_owned(),
            copies: copies(state, config)?,
            items,
        })
    }
}

/// Each config folder has its own copies, in a folder that is named after its
/// path.
fn copies(state: &Path, config: &Path) -> Result<PathBuf> {
    let config: PathBuf = std::path::absolute(config)?.components().collect();
    let name = config.file_name().unwrap_or_default().to_string_lossy();
    let hash = Sha256::digest(config.as_os_str().as_encoded_bytes());
    let hash = format!("{hash:x}");
    Ok(state.join("copies").join(format!("{name}-{}", &hash[..8])))
}

/// `$OCEAN_AGENTS_DIR`, else `agents` in the config folder.
pub fn agents(config: &Path) -> PathBuf {
    set("OCEAN_AGENTS_DIR").unwrap_or_else(|| config.join("agents"))
}

/// `$OCEAN_DB_PATH`, else `rooms.db` in the config folder.
pub fn rooms_database(config: &Path) -> PathBuf {
    set("OCEAN_DB_PATH").unwrap_or_else(|| config.join(ROOMS_DATABASE))
}

/// `$OCEAN_TITLES_DB_PATH`, else `titles.db` in the config folder.
pub fn titles_database(config: &Path) -> PathBuf {
    set("OCEAN_TITLES_DB_PATH").unwrap_or_else(|| config.join("titles.db"))
}

/// Beside `rooms.db`, whose rows name the files in it.
pub fn room_attachments(config: &Path) -> PathBuf {
    rooms_database(config).with_file_name("room-attachments")
}

fn set(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from)
}

/// Makes this process the only one on the data of `config`, until the file is
/// closed. It fails while a daemon runs there, however its address or the path of
/// its config folder is written.
pub fn lock_data(config: &Path) -> Result<File> {
    let store = config.join("sessions");
    fs::create_dir_all(&store)
        .with_context(|| format!("creating session store {}", store.display()))?;
    let path = store.canonicalize()?.join("sessions.lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening session store lock {}", path.display()))?;
    fs2::FileExt::try_lock_exclusive(&lock)
        .with_context(|| format!("session store already owned: {}", config.display()))?;
    Ok(lock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_folder_has_its_own_copies_however_its_path_is_written() {
        let name = |config: &str| {
            let folder = copies(Path::new("/state"), Path::new(config)).unwrap();
            assert_eq!(folder.parent(), Some(Path::new("/state/copies")));
            folder.file_name().unwrap().to_str().unwrap().to_owned()
        };
        assert!(name("/home/ada/.config/ocean-rs").starts_with("ocean-rs-"));
        assert_eq!(name("/data/ocean"), name("/data//ocean/"));
        assert_ne!(name("/data/ocean"), name("/other/ocean"));
    }

    #[test]
    fn only_one_process_has_the_data_at_a_time() {
        let config = tempfile::tempdir().unwrap();
        let first = lock_data(config.path()).unwrap();
        let error = lock_data(config.path()).unwrap_err().to_string();
        assert!(error.contains("session store already owned"), "{error}");
        drop(first);
        lock_data(config.path()).unwrap();
    }
}
