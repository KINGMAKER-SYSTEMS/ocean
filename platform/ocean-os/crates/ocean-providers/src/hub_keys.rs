//! The keys with which other machines borrow the logins of this Ocean:
//! `hub-keys.json` in the config folder. Such a key opens the login hub's one route
//! and nothing else.
//!
//! The file holds the hash of each key, so a key is shown once, when it is made. The
//! daemon reads the file for every request: a new key works at once, and one that was
//! removed no longer does.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::ensure;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::auth_file::{lock_auth_file, AuthFileGuard};

/// The layout of the file. One with a higher number is left alone.
const VERSION: u32 = 1;
const MAX_NAME_CHARS: usize = 40;

#[derive(Debug, Clone)]
pub struct HubKeys {
    path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubKey {
    pub name: String,
    sha256: String,
    /// Unix time in seconds.
    pub created_at: i64,
}

#[derive(Serialize, Deserialize)]
struct KeyFile {
    version: u32,
    keys: Vec<HubKey>,
}

impl HubKeys {
    pub fn in_config_dir(config_dir: &Path) -> Self {
        Self {
            path: config_dir.join("hub-keys.json"),
        }
    }

    pub fn list(&self) -> anyhow::Result<Vec<HubKey>> {
        self.keys(fs::read(&self.path))
    }

    /// Whether `key` is in the file.
    pub fn accept(&self, key: &str) -> anyhow::Result<bool> {
        let hash = sha256(key);
        Ok(self.list()?.iter().any(|known| known.sha256 == hash))
    }

    /// Make a key for the machine called `name`. Only the caller ever sees it.
    pub fn add(&self, name: &str) -> anyhow::Result<String> {
        let name = name.trim();
        ensure!(
            (1..=MAX_NAME_CHARS).contains(&name.chars().count())
                && !name.chars().any(char::is_control),
            "a name has 1 to {MAX_NAME_CHARS} characters on one line"
        );
        let guard = lock_auth_file(&self.path)?;
        let mut keys = self.keys(guard.read())?;
        ensure!(
            keys.iter().all(|key| key.name != name),
            "there is already a key with the name `{name}`"
        );
        let mut secret = [0; 32];
        getrandom::fill(&mut secret).map_err(io::Error::other)?;
        let key = format!("ocean-hub-{}", URL_SAFE_NO_PAD.encode(secret));
        keys.push(HubKey {
            name: name.into(),
            sha256: sha256(&key),
            created_at: crate::unix_epoch_secs(),
        });
        save(&guard, keys)?;
        Ok(key)
    }

    /// Whether there was a key with this name.
    pub fn remove(&self, name: &str) -> anyhow::Result<bool> {
        let guard = lock_auth_file(&self.path)?;
        let mut keys = self.keys(guard.read())?;
        let before = keys.len();
        keys.retain(|key| key.name != name.trim());
        let removed = keys.len() < before;
        if removed {
            save(&guard, keys)?;
        }
        Ok(removed)
    }

    fn keys(&self, file: io::Result<Vec<u8>>) -> anyhow::Result<Vec<HubKey>> {
        let path = self.path.display();
        let file: KeyFile = match file {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| anyhow::anyhow!("{path} cannot be read: {error}"))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => anyhow::bail!("{path} cannot be read: {error}"),
        };
        ensure!(file.version <= VERSION, "{path} is from a newer Ocean");
        Ok(file.keys)
    }
}

fn save(guard: &AuthFileGuard, keys: Vec<HubKey>) -> anyhow::Result<()> {
    let file = KeyFile {
        version: VERSION,
        keys,
    };
    Ok(guard.publish(&serde_json::to_vec_pretty(&file)?)?)
}

fn sha256(key: &str) -> String {
    format!("{:x}", Sha256::digest(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_works_from_when_it_is_made_until_it_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let keys = HubKeys::in_config_dir(dir.path());
        assert!(keys.list().unwrap().is_empty());
        let accept = |key: &str| keys.accept(key).unwrap();
        assert!(!accept(""));

        let studio = keys.add(" studio ").unwrap();
        let laptop = keys.add("laptop").unwrap();
        assert_ne!(studio, laptop);
        assert!(crate::valid_login_hub_key(&studio));
        assert!(accept(&studio) && accept(&laptop));
        assert!(!accept(&studio[..studio.len() - 1]) && !accept(""));
        let error = keys.add("studio").unwrap_err().to_string();
        assert!(error.contains("already a key"), "{error}");
        let names = keys.list().unwrap().into_iter().map(|key| key.name);
        assert_eq!(names.collect::<Vec<_>>(), ["studio", "laptop"]);

        assert!(keys.remove("studio").unwrap());
        assert!(!keys.remove("studio").unwrap());
        assert!(!accept(&studio) && accept(&laptop));
    }

    #[test]
    fn the_file_never_holds_a_key_and_belongs_to_its_owner_alone() {
        let dir = tempfile::tempdir().unwrap();
        let keys = HubKeys::in_config_dir(dir.path());
        let key = keys.add("studio").unwrap();
        let file = fs::read_to_string(dir.path().join("hub-keys.json")).unwrap();
        assert!(file.contains("studio") && !file.contains(&key[10..]));
        // What the file holds is no key either.
        assert!(!keys.accept(&sha256(&key)).unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let file = fs::metadata(dir.path().join("hub-keys.json")).unwrap();
            assert_eq!(file.permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn a_file_that_this_ocean_cannot_read_opens_nothing_and_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let keys = HubKeys::in_config_dir(dir.path());
        let key = keys.add("studio").unwrap();
        let path = dir.path().join("hub-keys.json");
        let newer = fs::read_to_string(&path).unwrap();
        let newer = newer.replace("\"version\": 1", "\"version\": 2");
        for text in [newer.as_str(), "{"] {
            fs::write(&path, text).unwrap();
            assert!(keys.accept(&key).is_err());
            assert!(keys.add("laptop").is_err() && keys.remove("studio").is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn a_name_is_one_short_line() {
        let dir = tempfile::tempdir().unwrap();
        let keys = HubKeys::in_config_dir(dir.path());
        for name in ["", "  ", "a\nb", &"x".repeat(41)] {
            assert!(keys.add(name).is_err(), "{name:?}");
        }
        assert!(keys.add(&"ü".repeat(40)).is_ok());
    }
}
