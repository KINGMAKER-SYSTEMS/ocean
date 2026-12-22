//! Hashed, expiring Surface sign-in sessions.
//!
//! Each login mints a fresh random bearer token. Only its SHA-256 hash, an
//! expiry, and a fingerprint of the credentials are kept, both in memory and in
//! a mode-0600 records file beside the session secret. A restart keeps valid
//! sessions; changing the secret or the configured credentials invalidates them.

use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
use base64::Engine;
use sha2::{Digest, Sha256};

use super::{
    constant_time_eq, create_session_secret_file, read_mode_0600_secret, SESSION_MAX_AGE_SECONDS,
};

const TOKEN_BYTES: usize = 32;
const IN_MEMORY_FINGERPRINT: &str = "in-memory";

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct SessionRecord {
    hash: String,
    expires_at: u64,
    fingerprint: String,
}

pub(crate) struct SessionStore {
    path: Option<PathBuf>,
    fingerprint: String,
    records: Vec<SessionRecord>,
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn hash_token(token: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

impl SessionStore {
    /// Load persisted records (if any) and drop those that are expired or were
    /// issued under a different credential fingerprint.
    pub(crate) fn load(path: Option<PathBuf>, fingerprint: String) -> anyhow::Result<Self> {
        let records: Vec<SessionRecord> = match path.as_deref() {
            Some(path) if path.exists() => {
                let raw = read_mode_0600_secret(path, "surface session records")?;
                serde_json::from_str(&raw).context("parsing surface session records")?
            }
            _ => Vec::new(),
        };
        let mut store = Self {
            path,
            fingerprint,
            records,
        };
        store.prune(now_secs());
        Ok(store)
    }

    pub(crate) fn in_memory() -> Self {
        Self {
            path: None,
            fingerprint: IN_MEMORY_FINGERPRINT.to_owned(),
            records: Vec::new(),
        }
    }

    /// In-memory store that already accepts `token` until the end of time. Used
    /// by test harnesses that present a fixed session cookie.
    pub(crate) fn in_memory_with_token(token: String) -> Self {
        let mut store = Self::in_memory();
        store.insert_hash(&token, u64::MAX);
        store
    }

    fn insert_hash(&mut self, token: &str, expires_at: u64) {
        self.records.push(SessionRecord {
            hash: hash_token(token),
            expires_at,
            fingerprint: self.fingerprint.clone(),
        });
    }

    /// Mint a session for a successful login and persist its hashed record.
    pub(crate) fn issue(&mut self, now: u64) -> anyhow::Result<String> {
        let mut bytes = [0_u8; TOKEN_BYTES];
        getrandom::fill(&mut bytes)
            .map_err(|e| anyhow::anyhow!("OS randomness required for session token: {e}"))?;
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        self.insert_hash(&token, now.saturating_add(SESSION_MAX_AGE_SECONDS));
        if let Err(error) = self.save() {
            self.records.pop();
            return Err(error);
        }
        Ok(token)
    }

    /// True only for a live session whose fingerprint matches the current one.
    pub(crate) fn contains(&mut self, token: &str, now: u64) -> bool {
        self.prune(now);
        let candidate = hash_token(token);
        // Fold without short-circuit so the scan time does not reveal the index.
        self.records.iter().fold(false, |found, record| {
            constant_time_eq(candidate.as_bytes(), record.hash.as_bytes()) | found
        })
    }

    /// Remove only the presented session. Other sessions stay valid.
    pub(crate) fn revoke(&mut self, token: &str) -> anyhow::Result<()> {
        let candidate = hash_token(token);
        let before = self.records.len();
        self.records
            .retain(|record| !constant_time_eq(candidate.as_bytes(), record.hash.as_bytes()));
        if self.records.len() == before {
            return Ok(());
        }
        self.save()
    }

    fn prune(&mut self, now: u64) {
        let fingerprint = &self.fingerprint;
        self.records
            .retain(|record| record.expires_at > now && record.fingerprint == *fingerprint);
    }

    /// Write the records via a mode-0600 temp file and atomic rename.
    fn save(&self) -> anyhow::Result<()> {
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        let body = serde_json::to_vec(&self.records).context("encoding surface session records")?;
        let tmp = path.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut file =
            create_session_secret_file(&tmp).context("creating surface session records")?;
        file.write_all(&body)
            .context("writing surface session records")?;
        file.sync_all().context("syncing surface session records")?;
        drop(file);
        std::fs::rename(&tmp, path).context("replacing surface session records")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_logins_produce_different_tokens() {
        let now = now_secs();
        let mut store = SessionStore::in_memory();
        let first = store.issue(now).unwrap();
        let second = store.issue(now).unwrap();
        assert_ne!(first, second);
        assert!(store.contains(&first, now));
        assert!(store.contains(&second, now));
    }

    #[test]
    fn logout_removes_only_the_presented_session() {
        let now = now_secs();
        let mut store = SessionStore::in_memory();
        let kept = store.issue(now).unwrap();
        let revoked = store.issue(now).unwrap();
        store.revoke(&revoked).unwrap();
        assert!(!store.contains(&revoked, now));
        assert!(store.contains(&kept, now));
    }

    #[test]
    fn expired_session_is_rejected_and_pruned() {
        let now = now_secs();
        let mut store = SessionStore::in_memory();
        let token = store.issue(now).unwrap();
        assert!(store.contains(&token, now + SESSION_MAX_AGE_SECONDS - 1));
        assert!(!store.contains(&token, now + SESSION_MAX_AGE_SECONDS));
        assert!(store.records.is_empty());
    }

    #[test]
    fn store_never_contains_the_plain_token() {
        let now = now_secs();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records.json");
        let mut store = SessionStore::load(Some(path.clone()), "fp".to_owned()).unwrap();
        let token = store.issue(now).unwrap();
        assert!(store.records.iter().all(|record| record.hash != token));
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(!on_disk.contains(token.as_str()));
        assert!(!format!(
            "{:?}",
            store.records.iter().map(|r| &r.hash).collect::<Vec<_>>()
        )
        .contains(token.as_str()));
    }

    #[test]
    fn persisted_sessions_survive_restart_until_credentials_change() {
        let now = now_secs();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records.json");
        let token = SessionStore::load(Some(path.clone()), "old".to_owned())
            .unwrap()
            .issue(now)
            .unwrap();

        let mut restarted = SessionStore::load(Some(path.clone()), "old".to_owned()).unwrap();
        assert!(restarted.contains(&token, now));

        let mut rotated = SessionStore::load(Some(path), "new".to_owned()).unwrap();
        assert!(!rotated.contains(&token, now));
        assert!(rotated.records.is_empty());
    }
}
