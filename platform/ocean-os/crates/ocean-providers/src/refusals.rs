//! Persisted credential-scoped provider refusal observations.
//!
//! Storage only: nothing here sends requests, edits the model catalog, or
//! changes fallback behavior. Observation and catalog consumers call in. The
//! store file lives under the Ocean config directory and holds only a
//! credential fingerprint, a refusal scope, a reason and an expiry — never a
//! credential or a provider error body.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::auth_file::lock_auth_file;
use crate::{ProviderId, SecretString};

/// Longest a recorded refusal can block: six hours after it was recorded,
/// even when the provider reports a later quota reset.
pub const MAX_REFUSAL_TTL: Duration = Duration::from_secs(6 * 3600);

/// Fingerprint stand-in for an account observed with no credential at all.
const NO_CREDENTIAL_FINGERPRINT: &str = "nocredential";

/// Why a provider refused work for a credential. Serialized verbatim into the
/// store file; provider error bodies never become a reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnreadyReason {
    NoCredential,
    Unauthenticated,
    NoBalance,
    NoSubscription,
    QuotaExhausted,
    CliUnavailable,
}

/// One provider refusal to record. Carries no credential and no error body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefusalObservation {
    pub reason: UnreadyReason,
    /// Provider-reported quota reset in Unix seconds, when it supplies one.
    pub ready_again_at: Option<i64>,
}

/// Opaque account scope: one provider plus one credential fingerprint.
/// Built only through [`account_key`], so a different credential or provider
/// yields a different scope and never inherits a refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusalAccount {
    provider: ProviderId,
    pub(crate) fingerprint: String,
}

impl RefusalAccount {
    /// String form used as the file key: provider plus fingerprint.
    fn store_key(&self) -> String {
        format!("{}:{}", self.provider.as_str(), self.fingerprint)
    }
}

/// Scope one provider credential's refusals; `None` is the account observed
/// without any credential. The credential itself only ever becomes a
/// SHA-256 fingerprint.
pub fn account_key(provider: &ProviderId, credential: Option<&SecretString>) -> RefusalAccount {
    let fingerprint = match credential {
        Some(secret) => format!("{:x}", Sha256::digest(secret.expose().as_bytes())),
        None => NO_CREDENTIAL_FINGERPRINT.to_string(),
    };
    RefusalAccount {
        provider: provider.clone(),
        fingerprint,
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RefusalFile {
    /// Keyed by provider and credential fingerprint: a different provider or
    /// credential reads a different entry and never inherits a refusal.
    #[serde(default)]
    accounts: BTreeMap<String, AccountRefusals>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AccountRefusals {
    /// Refusal with no model scope: this provider for this credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_wide: Option<StoredRefusal>,
    /// Refusals scoped to one model each; sibling entries stand alone.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    models: BTreeMap<String, StoredRefusal>,
}

/// One persisted refusal: scope, reason, expiry. The credential fingerprint
/// lives on the account key; the file never carries the credential itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredRefusal {
    /// `None` scopes the refusal provider-wide; `Some(id)` scopes it to one
    /// model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    reason: UnreadyReason,
    /// Unix seconds when the refusal ends. A record without an expiry, as
    /// from a hand-edited file, never blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ready_again_at: Option<i64>,
}

/// Handle to the persisted refusal store. Cheap to clone; every write takes
/// the shared auth-file custody lock and publishes atomically, so concurrent
/// recorders merge instead of losing updates.
#[derive(Debug, Clone)]
pub struct RefusalStore {
    path: PathBuf,
}

impl RefusalStore {
    /// Store file under the selected Ocean config directory; `None` when no
    /// home can be selected.
    pub fn in_config_dir() -> Option<Self> {
        crate::default_config_dir().map(|dir| Self {
            path: dir.join("provider-refusals.json"),
        })
    }

    /// Store at an explicit path. Tests and callers that mirror the daemon's
    /// store inject the location instead of mutating the environment.
    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Record one observation for `account`, or clear with `refusal: None`.
    /// A refusal without a model blocks the provider for that credential; a
    /// model-scoped one blocks only that model. Success clears the
    /// provider-wide refusal and `model`'s own refusal, leaving other models'
    /// entries alone. Expiry is the earlier of the observation's reset or
    /// [`MAX_REFUSAL_TTL`]. Publishing prunes expired entries, and a store
    /// that cannot be read aborts the update instead of replacing it.
    pub fn record(
        &self,
        account: &RefusalAccount,
        model: Option<&str>,
        refusal: Option<RefusalObservation>,
        now: i64,
    ) -> io::Result<()> {
        let guard = lock_auth_file(&self.path).map_err(io::Error::other)?;
        let mut file: RefusalFile = match guard.read() {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            // A missing store is an empty store; any other read failure is an
            // abort: publishing over an unreadable store could silently clear
            // unrelated active refusals.
            Err(error) if error.kind() == io::ErrorKind::NotFound => RefusalFile::default(),
            Err(error) => return Err(error),
        };
        let pruned = prune_expired(&mut file, now);
        let changed = {
            let state = file.accounts.entry(account.store_key()).or_default();
            match refusal {
                Some(observation) => {
                    let entry = StoredRefusal {
                        model: model.map(str::to_string),
                        reason: observation.reason,
                        ready_again_at: Some(expires_at(observation.ready_again_at, now)),
                    };
                    match model {
                        Some(model) => state.models.insert(model.to_string(), entry),
                        None => state.provider_wide.replace(entry),
                    };
                    true
                }
                None => {
                    let mut cleared = state.provider_wide.take().is_some();
                    if let Some(model) = model {
                        cleared |= state.models.remove(model).is_some();
                    }
                    cleared
                }
            }
        };
        if !changed && !pruned {
            return Ok(());
        }
        file.accounts
            .retain(|_, state| state.provider_wide.is_some() || !state.models.is_empty());
        let bytes = serde_json::to_vec(&file)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        guard
            .publish(&bytes)
            .map_err(|error| io::Error::new(error.kind(), error.to_string()))
    }

    /// Active refusal for `account` at `now`, if any: `Some(reason)` blocks
    /// until `ready_again_at`, `None` does not. A provider-wide refusal
    /// answers for every model; a model-scoped one only for that model.
    /// Reads rely on atomic publication and report no data on a missing,
    /// unreadable or malformed file.
    pub fn availability(
        &self,
        account: &RefusalAccount,
        model: Option<&str>,
        now: i64,
    ) -> Option<UnreadyReason> {
        let bytes = std::fs::read(&self.path).ok()?;
        let file: RefusalFile = serde_json::from_slice(&bytes).ok()?;
        let state = file.accounts.get(&account.store_key())?;
        if let Some(refusal) = &state.provider_wide {
            if is_active(refusal, now) {
                return Some(refusal.reason);
            }
        }
        state
            .models
            .get(model?)
            .filter(|refusal| is_active(refusal, now))
            .map(|refusal| refusal.reason)
    }
}

fn is_active(refusal: &StoredRefusal, now: i64) -> bool {
    refusal
        .ready_again_at
        .is_some_and(|ready_again_at| now < ready_again_at)
}

/// Drop expired provider and model entries and the accounts they empty, so
/// rotated-out credential scopes and retired models do not accumulate.
/// Returns whether anything was removed.
fn prune_expired(file: &mut RefusalFile, now: i64) -> bool {
    let mut pruned = false;
    let is_expired =
        |refusal: &StoredRefusal| refusal.ready_again_at.is_some_and(|ready| ready <= now);
    file.accounts.retain(|_, state| {
        if state.provider_wide.as_ref().is_some_and(&is_expired) {
            state.provider_wide = None;
            pruned = true;
        }
        let before = state.models.len();
        state.models.retain(|_, refusal| !is_expired(refusal));
        pruned |= state.models.len() != before;
        state.provider_wide.is_some() || !state.models.is_empty()
    });
    pruned
}
/// The earlier of the supplied reset and the six-hour cap from `now`.
fn expires_at(ready_again_at: Option<i64>, now: i64) -> i64 {
    let cap = now.saturating_add(MAX_REFUSAL_TTL.as_secs() as i64);
    ready_again_at.map_or(cap, |reset| reset.min(cap))
}

#[cfg(test)]
mod tests {
    use super::*;
    use UnreadyReason::*;

    const NOW: i64 = 1_000;
    const RESET: i64 = NOW + 600;

    fn new_store(dir: &Path) -> RefusalStore {
        RefusalStore::at(dir.join("provider-refusals.json"))
    }

    fn credential(value: &str) -> SecretString {
        SecretString::new(value).expect("test credential is non-empty")
    }

    fn refused(reason: UnreadyReason, ready_again_at: Option<i64>) -> Option<RefusalObservation> {
        Some(RefusalObservation {
            reason,
            ready_again_at,
        })
    }

    /// Record at `NOW`, the instant every non-expiry test observes at.
    fn write(
        store: &RefusalStore,
        account: &RefusalAccount,
        model: Option<&str>,
        refusal: Option<RefusalObservation>,
        now: i64,
    ) {
        store.record(account, model, refusal, now).unwrap();
    }

    fn avail(
        store: &RefusalStore,
        account: &RefusalAccount,
        model: Option<&str>,
        now: i64,
    ) -> Option<UnreadyReason> {
        store.availability(account, model, now)
    }

    fn read_file(path: &Path) -> RefusalFile {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn a_recorded_refusal_survives_reopening_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let account = account_key(&ProviderId::OpenAiCodex, Some(&credential("token-a")));
        let store = new_store(dir.path());
        write(
            &store,
            &account,
            Some("gpt-6.2-sol"),
            refused(QuotaExhausted, Some(RESET)),
            NOW,
        );
        assert_eq!(
            avail(
                &new_store(dir.path()),
                &account,
                Some("gpt-6.2-sol"),
                NOW + 1
            ),
            Some(QuotaExhausted)
        );
    }

    #[test]
    fn a_different_credential_or_provider_never_inherits_a_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let account = account_key(&ProviderId::OpenAi, Some(&credential("token-one")));
        let renewed = account_key(&ProviderId::OpenAi, Some(&credential("token-two")));
        let elsewhere = account_key(&ProviderId::DeepSeek, Some(&credential("token-one")));
        let no_credential = account_key(&ProviderId::OpenAi, None);
        assert_ne!(account, renewed);
        assert_ne!(account, elsewhere);
        assert_ne!(account, no_credential);
        let store = new_store(dir.path());
        write(
            &store,
            &account,
            Some("gpt-5.6"),
            refused(QuotaExhausted, Some(RESET)),
            NOW,
        );
        write(
            &store,
            &no_credential,
            None,
            refused(NoCredential, Some(RESET)),
            NOW,
        );
        let opened = new_store(dir.path());
        assert_eq!(avail(&opened, &renewed, Some("gpt-5.6"), NOW + 1), None);
        assert_eq!(avail(&opened, &elsewhere, Some("gpt-5.6"), NOW + 1), None);
        assert_eq!(
            avail(&opened, &no_credential, Some("gpt-5.6"), NOW + 1),
            Some(NoCredential)
        );
    }

    #[test]
    fn a_model_refusal_blocks_only_that_model() {
        let dir = tempfile::tempdir().unwrap();
        let account = account_key(&ProviderId::KimiCoding, Some(&credential("token-k")));
        let store = new_store(dir.path());
        write(
            &store,
            &account,
            Some("kimi-k3"),
            refused(NoSubscription, Some(RESET)),
            NOW,
        );
        assert_eq!(
            avail(&store, &account, Some("kimi-k3"), NOW + 1),
            Some(NoSubscription)
        );
        assert_eq!(avail(&store, &account, Some("kimi-k3-256k"), NOW + 1), None);
        assert_eq!(avail(&store, &account, None, NOW + 1), None);
    }

    #[test]
    fn a_provider_wide_refusal_answers_for_every_model() {
        let dir = tempfile::tempdir().unwrap();
        let account = account_key(&ProviderId::Grok, Some(&credential("token-g")));
        let store = new_store(dir.path());
        write(
            &store,
            &account,
            None,
            refused(CliUnavailable, Some(RESET)),
            NOW,
        );
        assert_eq!(avail(&store, &account, None, NOW + 1), Some(CliUnavailable));
        assert_eq!(
            avail(&store, &account, Some("grok-4.7"), NOW + 1),
            Some(CliUnavailable)
        );
    }

    #[test]
    fn success_clears_the_provider_wide_and_that_model_only() {
        let dir = tempfile::tempdir().unwrap();
        let account = account_key(&ProviderId::Kimi, Some(&credential("token-m")));
        let store = new_store(dir.path());
        write(
            &store,
            &account,
            None,
            refused(Unauthenticated, Some(NOW + 5_000)),
            NOW,
        );
        write(
            &store,
            &account,
            Some("m1"),
            refused(NoBalance, Some(RESET)),
            NOW,
        );
        write(
            &store,
            &account,
            Some("m2"),
            refused(NoBalance, Some(RESET)),
            NOW,
        );
        assert_eq!(
            avail(&store, &account, Some("m1"), NOW + 1),
            Some(Unauthenticated)
        );
        write(&store, &account, Some("m1"), None, NOW);
        assert_eq!(avail(&store, &account, None, NOW + 1), None);
        assert_eq!(avail(&store, &account, Some("m1"), NOW + 1), None);
        assert_eq!(
            avail(&store, &account, Some("m2"), NOW + 1),
            Some(NoBalance)
        );
    }

    #[test]
    fn a_refusal_is_active_up_to_ready_again_at_and_expired_at_it() {
        let dir = tempfile::tempdir().unwrap();
        let account = account_key(&ProviderId::Anthropic, Some(&credential("token-x")));
        let store = new_store(dir.path());
        write(
            &store,
            &account,
            Some("claude-opus-5-5"),
            refused(QuotaExhausted, Some(RESET)),
            NOW,
        );
        let reopened = RefusalStore::at(dir.path().join("provider-refusals.json"));
        assert_eq!(
            avail(&reopened, &account, Some("claude-opus-5-5"), RESET - 1),
            Some(QuotaExhausted)
        );
        assert_eq!(
            avail(&reopened, &account, Some("claude-opus-5-5"), RESET),
            None
        );
    }

    #[test]
    fn expiry_is_the_earlier_of_reset_or_six_hours() {
        let dir = tempfile::tempdir().unwrap();
        let account = account_key(&ProviderId::OpenAi, Some(&credential("token-c")));
        let path = dir.path().join("provider-refusals.json");
        let store = new_store(dir.path());
        let cap = NOW + MAX_REFUSAL_TTL.as_secs() as i64;
        write(
            &store,
            &account,
            Some("capped"),
            refused(NoBalance, Some(NOW + 10 * 3600)),
            NOW,
        );
        write(
            &store,
            &account,
            Some("reset"),
            refused(NoBalance, Some(NOW + 60)),
            NOW,
        );
        write(
            &store,
            &account,
            Some("no-reset"),
            refused(NoBalance, None),
            NOW,
        );
        let models = &read_file(&path).accounts[&account.store_key()].models;
        assert_eq!(models["capped"].ready_again_at, Some(cap));
        assert_eq!(models["reset"].ready_again_at, Some(NOW + 60));
        assert_eq!(models["no-reset"].ready_again_at, Some(cap));
    }

    #[test]
    fn concurrent_recordings_keep_every_update() {
        let dir = tempfile::tempdir().unwrap();
        let account = account_key(&ProviderId::Anthropic, Some(&credential("shared-token")));
        let path = dir.path().to_path_buf();
        std::thread::scope(|scope| {
            for model in ["model-a", "model-b"] {
                let (account, path) = (&account, &path);
                scope.spawn(move || {
                    write(
                        &new_store(path),
                        account,
                        Some(model),
                        refused(NoBalance, Some(RESET)),
                        NOW,
                    );
                });
            }
        });
        let store = new_store(&path);
        assert_eq!(
            avail(&store, &account, Some("model-a"), NOW + 1),
            Some(NoBalance)
        );
        assert_eq!(
            avail(&store, &account, Some("model-b"), NOW + 1),
            Some(NoBalance)
        );
    }

    #[test]
    fn the_store_file_never_contains_the_credential() {
        let secret = "sk-do-not-persist-9f2c1a";
        let dir = tempfile::tempdir().unwrap();
        let account = account_key(&ProviderId::Glm, Some(&credential(secret)));
        let path = dir.path().join("provider-refusals.json");
        write(
            &new_store(dir.path()),
            &account,
            Some("glm-5.3"),
            refused(NoBalance, Some(RESET)),
            NOW,
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(secret));
        assert_eq!(account.fingerprint.len(), 64);
        assert_ne!(account.fingerprint, secret);
        assert!(text.contains("no_balance"));
    }

    #[test]
    fn a_store_without_data_reports_no_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let account = account_key(&ProviderId::Cursor, Some(&credential("token-z")));
        assert_eq!(
            avail(&new_store(dir.path()), &account, Some("auto"), NOW),
            None
        );
    }

    #[test]
    #[cfg(unix)]
    fn an_unreadable_store_aborts_the_update_instead_of_replacing_it() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider-refusals.json");
        let account = account_key(&ProviderId::Anthropic, Some(&credential("token-a")));
        let store = new_store(dir.path());
        write(&store, &account, None, refused(NoBalance, Some(RESET)), NOW);
        let set_mode = |mode: u32| {
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            permissions.set_mode(mode);
            std::fs::set_permissions(&path, permissions).unwrap();
        };
        set_mode(0o000);
        let outcome = store.record(
            &account,
            Some("new-model"),
            refused(QuotaExhausted, Some(RESET)),
            NOW,
        );
        set_mode(0o644);
        assert!(outcome.is_err(), "the update must refuse to publish");
        let state = &read_file(&path).accounts[&account.store_key()];
        assert!(
            !state.models.contains_key("new-model"),
            "the new observation must not be readable after the failure"
        );
        assert_eq!(
            state.provider_wide.as_ref().map(|r| r.reason),
            Some(NoBalance),
            "the previous refusal stays; nothing replaced the store"
        );
    }

    #[test]
    fn publishing_prunes_expired_entries_and_empty_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider-refusals.json");
        let stale = account_key(&ProviderId::OpenAi, Some(&credential("rotated-away")));
        let live = account_key(&ProviderId::OpenAi, Some(&credential("current-token")));
        let store = new_store(dir.path());
        write(
            &store,
            &stale,
            Some("old-model"),
            refused(QuotaExhausted, Some(RESET)),
            NOW,
        );
        write(&store, &stale, None, refused(NoBalance, Some(RESET)), NOW);
        write(
            &store,
            &live,
            Some("stay"),
            refused(NoBalance, Some(NOW + 10_000)),
            NOW,
        );
        write(
            &store,
            &live,
            Some("expires"),
            refused(NoBalance, Some(RESET)),
            NOW,
        );
        // Recording past the earlier entries' expiry removes them and the
        // account they emptied; the still-active entry survives.
        store
            .record(
                &live,
                Some("fresh"),
                refused(QuotaExhausted, Some(RESET)),
                RESET,
            )
            .unwrap();
        let file = read_file(&path);
        assert!(!file.accounts.contains_key(&stale.store_key()));
        let live_state = &file.accounts[&live.store_key()];
        assert!(live_state.models.contains_key("stay"));
        assert!(live_state.models.contains_key("fresh"));
        assert!(!live_state.models.contains_key("expires"));
        assert!(live_state.provider_wide.is_none());
    }
}
