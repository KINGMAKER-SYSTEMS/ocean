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
    /// files, extensions, the browser profile and which devices may come in are
    /// not in it, and neither is `session-index.db`: the daemon makes that again
    /// from the chats, and compares it with them each time it reads it.
    ///
    /// `needs-you-seen.json` is missing until every Ocean in use skips a name that
    /// it does not know. Those from before #2694 refuse the whole copy.
    pub items: Vec<Source>,
}

impl Places {
    pub fn new(config: &Path, state: &Path) -> Result<Self> {
        let source = |name, path, kind| Source { name, path, kind };
        let in_config = |name, kind| source(name, config.join(name), kind);
        let items = vec![
            in_config("sessions", Kind::Folder),
            source("agents", agents(config), Kind::FilteredFolder),
            source("assistants", assistants(config), Kind::FilteredFolder),
            source("skills", skills(config), Kind::FilteredFolder),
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
            in_config("permission_mode_pref", Kind::File),
            in_config("yolo_pref", Kind::File),
            in_config("last_model", Kind::File),
        ];
        Ok(Self {
            config: config.to_owned(),
            state: state.to_owned(),
            copies: copies(state, config)?,
            items,
        })
    }
}

fn copies(state: &Path, config: &Path) -> Result<PathBuf> {
    of_one_ocean(state, "copies", config)
}

/// What was learned of the code of repositories. All Oceans with this state folder share it.
pub fn code_indexes(state: &Path) -> PathBuf {
    state.join("code")
}

/// Where the commands of one Ocean leave their output.
pub fn jobs(state: &Path, config: &Path) -> Result<PathBuf> {
    of_one_ocean(state, "jobs", config)
}

/// What the walls of one Ocean recorded.
pub fn walls(state: &Path, config: &Path) -> Result<PathBuf> {
    of_one_ocean(state, "walls", config)
}

/// Several Oceans share the state folder, so what belongs to one of them is in a
/// folder that is named after the path of its config folder without links.
fn of_one_ocean(state: &Path, kind: &str, config: &Path) -> Result<PathBuf> {
    let config = without_links(config)?;
    let name = config.file_name().unwrap_or_default().to_string_lossy();
    let hash = Sha256::digest(config.as_os_str().as_encoded_bytes());
    let hash = format!("{hash:x}");
    Ok(state.join(kind).join(format!("{name}-{}", &hash[..8])))
}

/// Also for a folder that is gone: only the folders above it that are there can be
/// links.
fn without_links(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut above = path.ancestors();
    let resolved = above.find_map(|there| {
        let rest = path.strip_prefix(there).ok()?;
        Some(there.canonicalize().ok()?.join(rest))
    });
    Ok(resolved.unwrap_or(path).components().collect())
}

/// `$OCEAN_AGENTS_DIR`, else `agents` in the config folder.
pub fn agents(config: &Path) -> PathBuf {
    set("OCEAN_AGENTS_DIR").unwrap_or_else(|| config.join("agents"))
}

/// What each client tells the model: `$OCEAN_ASSISTANTS_DIR`, else `assistants` in
/// the config folder.
pub(crate) fn assistants(config: &Path) -> PathBuf {
    set("OCEAN_ASSISTANTS_DIR").unwrap_or_else(|| config.join("assistants"))
}

/// `$OCEAN_SKILLS_DIR`, else `skills` in the config folder.
pub fn skills(config: &Path) -> PathBuf {
    set("OCEAN_SKILLS_DIR").unwrap_or_else(|| config.join("skills"))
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
    let value = std::env::var_os(name).filter(|value| !value.is_empty());
    value.map(PathBuf::from)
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

    /// A restore and a daemon can have the path in different forms.
    #[cfg(unix)]
    #[test]
    fn a_config_folder_has_the_same_copies_through_a_link_and_when_it_is_gone() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("disk/ocean");
        fs::create_dir_all(&config).unwrap();
        let link = home.path().join("link");
        std::os::unix::fs::symlink(home.path().join("disk"), &link).unwrap();
        let of = |config: &Path| copies(Path::new("/state"), config).unwrap();
        let expected = of(&config);
        assert_eq!(of(&link.join("ocean")), expected);
        fs::remove_dir(&config).unwrap();
        assert_eq!(of(&config), expected);
        assert_eq!(of(&link.join("ocean")), expected);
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
