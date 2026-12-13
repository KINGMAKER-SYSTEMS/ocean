//! Persisted provider and model refusals scoped to an observed credential.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{auth_file::lock_auth_file, ProviderId, SecretString};

/// Maximum lifetime of a refusal in seconds.
pub const MAX_REFUSAL_TTL: i64 = 6 * 60 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnreadyReason {
    NoCredential,
    Unauthenticated,
    NoBalance,
    NoSubscription,
    QuotaExhausted,
    CliUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefusalObservation {
    pub reason: UnreadyReason,
    /// Optional provider reset time in Unix seconds.
    pub ready_again_at: Option<i64>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct RefusalAccount(String);

pub fn account_key(provider: &ProviderId, credential: Option<&SecretString>) -> RefusalAccount {
    let fingerprint = credential.map_or_else(
        || "nocredential".to_owned(),
        |secret| format!("{:x}", Sha256::digest(secret.expose().as_bytes())),
    );
    RefusalAccount(format!("{}:{fingerprint}", provider.as_str()))
}

#[derive(Default, Deserialize, Serialize)]
struct AccountRefusals {
    provider_wide: Option<StoredRefusal>,
    models: BTreeMap<String, StoredRefusal>,
}

#[derive(Deserialize, Serialize)]
struct StoredRefusal {
    model: Option<String>,
    reason: UnreadyReason,
    ready_again_at: i64,
}

type Refusals = BTreeMap<String, AccountRefusals>;

pub struct RefusalStore {
    path: PathBuf,
}

impl RefusalStore {
    pub fn in_config_dir(config_dir: &Path) -> Self {
        Self::at(config_dir.join("provider-refusals.json"))
    }

    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Record a refusal for a model, or for the provider when `model` is absent.
    /// A success clears the provider-wide refusal and the supplied model's refusal.
    /// Timestamps are in Unix seconds.
    pub fn record(
        &self,
        account: &RefusalAccount,
        model: Option<&str>,
        refusal: Option<RefusalObservation>,
        now: i64,
    ) -> anyhow::Result<()> {
        let guard = lock_auth_file(self.path())?;
        let mut refusals: Refusals = match guard.read() {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.into()),
        };
        prune_expired(&mut refusals, now);
        let scopes = refusals.entry(account.0.clone()).or_default();
        if let Some(observation) = refusal {
            let cap = now.saturating_add(MAX_REFUSAL_TTL);
            let stored = StoredRefusal {
                model: model.map(str::to_owned),
                reason: observation.reason,
                ready_again_at: observation.ready_again_at.unwrap_or(cap).min(cap),
            };
            if let Some(model) = model {
                scopes.models.insert(model.to_owned(), stored);
            } else {
                scopes.provider_wide = Some(stored);
            }
        } else {
            scopes.provider_wide = None;
            if let Some(model) = model {
                scopes.models.remove(model);
            }
            if scopes.models.is_empty() {
                refusals.remove(&account.0);
            }
        }

        guard.publish(&serde_json::to_vec(&refusals)?)?;
        Ok(())
    }

    /// Return the active refusal, preferring provider-wide scope. An unreadable
    /// store supplies no observation.
    pub fn availability(
        &self,
        account: &RefusalAccount,
        model: &str,
        now: i64,
    ) -> Option<UnreadyReason> {
        let refusals: Refusals = serde_json::from_slice(&fs::read(self.path()).ok()?).ok()?;
        let scopes = refusals.get(&account.0)?;
        scopes
            .provider_wide
            .iter()
            .chain(scopes.models.get(model))
            .find(|refusal| now < refusal.ready_again_at)
            .map(|refusal| refusal.reason)
    }
}

/// Drop expired provider and model entries and the accounts they empty, so
/// rotated-out credential scopes and retired models do not accumulate.
fn prune_expired(refusals: &mut Refusals, now: i64) {
    refusals.retain(|_, scopes| {
        if scopes
            .provider_wide
            .as_ref()
            .is_some_and(|refusal| refusal.ready_again_at <= now)
        {
            scopes.provider_wide = None;
        }
        scopes
            .models
            .retain(|_, refusal| refusal.ready_again_at > now);
        scopes.provider_wide.is_some() || !scopes.models.is_empty()
    });
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard};

    use super::*;

    const NOW: i64 = 1_000;
    const MODEL: &str = "model-a";
    const OTHER_MODEL: &str = "model-b";

    fn new_store() -> (tempfile::TempDir, RefusalStore, MutexGuard<'static, ()>) {
        // Custody uses a process-wide lock even for independent fixture directories.
        static FIXTURES: Mutex<()> = Mutex::new(());
        let fixture = FIXTURES.lock().unwrap_or_else(|error| error.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let store = RefusalStore::at(dir.path().join("provider-refusals.json"));
        (dir, store, fixture)
    }

    fn credential(value: &str) -> SecretString {
        SecretString::new(value).unwrap()
    }

    fn refused(reason: UnreadyReason, ready_again_at: Option<i64>) -> Option<RefusalObservation> {
        Some(RefusalObservation {
            reason,
            ready_again_at,
        })
    }

    fn write(
        store: &RefusalStore,
        account: &RefusalAccount,
        model: Option<&str>,
        refusal: Option<RefusalObservation>,
    ) {
        store.record(account, model, refusal, NOW).unwrap();
    }

    fn avail(store: &RefusalStore, account: &RefusalAccount, model: &str) -> Option<UnreadyReason> {
        store.availability(account, model, NOW)
    }

    fn read_file(store: &RefusalStore) -> serde_json::Value {
        serde_json::from_slice(&fs::read(store.path()).unwrap()).unwrap()
    }

    #[test]
    fn a_recorded_refusal_survives_reopening_the_store() {
        let (dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::OpenAi, Some(&credential("abc")));
        write(
            &store,
            &account,
            Some(MODEL),
            refused(UnreadyReason::QuotaExhausted, None),
        );
        drop(store);

        let reopened = RefusalStore::at(dir.path().join("provider-refusals.json"));
        assert_eq!(
            RefusalStore::in_config_dir(dir.path()).path(),
            reopened.path()
        );
        assert_eq!(
            avail(&reopened, &account, MODEL),
            Some(UnreadyReason::QuotaExhausted)
        );
        let file = read_file(&reopened);
        assert_eq!(
            file,
            serde_json::json!({
                "openai:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad": {
                    "provider_wide": null,
                    "models": {
                        MODEL: {
                            "model": MODEL,
                            "reason": "quota_exhausted",
                            "ready_again_at": NOW + MAX_REFUSAL_TTL
                        }
                    }
                }
            })
        );
    }

    #[test]
    fn a_different_credential_or_provider_never_inherits_a_refusal() {
        let (_dir, store, _fixture) = new_store();
        let first = credential("first");
        let account = account_key(&ProviderId::OpenAi, Some(&first));
        write(
            &store,
            &account,
            None,
            refused(UnreadyReason::Unauthenticated, None),
        );

        for other in [
            account_key(&ProviderId::OpenAi, Some(&credential("second"))),
            account_key(&ProviderId::Anthropic, Some(&first)),
            account_key(&ProviderId::OpenAi, None),
        ] {
            assert_eq!(avail(&store, &other, MODEL), None);
        }
        assert_eq!(
            avail(&store, &account, MODEL),
            Some(UnreadyReason::Unauthenticated)
        );
    }

    #[test]
    fn a_model_refusal_blocks_only_that_model() {
        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::OpenAi, None);
        write(
            &store,
            &account,
            Some(MODEL),
            refused(UnreadyReason::NoBalance, None),
        );

        assert_eq!(
            avail(&store, &account, MODEL),
            Some(UnreadyReason::NoBalance)
        );
        assert_eq!(avail(&store, &account, OTHER_MODEL), None);
    }

    #[test]
    fn a_provider_wide_refusal_answers_for_every_model() {
        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::Grok, None);
        write(
            &store,
            &account,
            None,
            refused(UnreadyReason::CliUnavailable, None),
        );

        assert_eq!(
            avail(&store, &account, MODEL),
            Some(UnreadyReason::CliUnavailable)
        );
        assert_eq!(
            avail(&store, &account, OTHER_MODEL),
            Some(UnreadyReason::CliUnavailable)
        );
        let stored = &read_file(&store)["grok:nocredential"]["provider_wide"];
        assert!(stored["model"].is_null());
        assert_eq!(stored["reason"], "cli_unavailable");
    }

    #[test]
    fn success_clears_the_provider_wide_and_that_model_only() {
        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::OpenAi, None);
        write(
            &store,
            &account,
            Some(MODEL),
            refused(UnreadyReason::NoBalance, None),
        );
        write(
            &store,
            &account,
            Some(OTHER_MODEL),
            refused(UnreadyReason::QuotaExhausted, None),
        );
        write(
            &store,
            &account,
            None,
            refused(UnreadyReason::NoSubscription, None),
        );

        assert_eq!(
            avail(&store, &account, OTHER_MODEL),
            Some(UnreadyReason::NoSubscription)
        );
        write(&store, &account, Some(MODEL), None);

        assert_eq!(avail(&store, &account, MODEL), None);
        assert_eq!(
            avail(&store, &account, OTHER_MODEL),
            Some(UnreadyReason::QuotaExhausted)
        );
    }

    #[test]
    fn a_refusal_is_active_up_to_ready_again_at_and_expired_at_it() {
        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::OpenAi, None);
        let reset = NOW + 30;
        write(
            &store,
            &account,
            None,
            refused(UnreadyReason::NoCredential, Some(reset)),
        );

        assert_eq!(
            store.availability(&account, MODEL, reset - 1),
            Some(UnreadyReason::NoCredential)
        );
        assert_eq!(store.availability(&account, MODEL, reset), None);
    }

    #[test]
    fn expiry_is_the_earlier_of_reset_or_six_hours() {
        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::OpenAi, None);
        let cap = NOW + 6 * 60 * 60;

        for (reset, expiry) in [
            (Some(NOW + 30), NOW + 30),
            (Some(cap + 1), cap),
            (None, cap),
        ] {
            write(
                &store,
                &account,
                Some(MODEL),
                refused(UnreadyReason::QuotaExhausted, reset),
            );
            assert_eq!(
                store.availability(&account, MODEL, expiry - 1),
                Some(UnreadyReason::QuotaExhausted)
            );
            assert_eq!(store.availability(&account, MODEL, expiry), None);
        }
    }

    #[test]
    fn publishing_prunes_expired_entries_and_empty_accounts() {
        let (_dir, store, _fixture) = new_store();
        let stale = account_key(&ProviderId::OpenAi, Some(&credential("rotated-away")));
        let live = account_key(&ProviderId::OpenAi, Some(&credential("current-token")));
        write(
            &store,
            &stale,
            Some("old-model"),
            refused(UnreadyReason::QuotaExhausted, Some(NOW + 600)),
        );
        write(
            &store,
            &stale,
            None,
            refused(UnreadyReason::NoBalance, Some(NOW + 600)),
        );
        write(
            &store,
            &live,
            Some("stay"),
            refused(UnreadyReason::NoBalance, Some(NOW + 10_000)),
        );
        write(
            &store,
            &live,
            Some("expires"),
            refused(UnreadyReason::NoBalance, Some(NOW + 600)),
        );

        store
            .record(
                &live,
                Some("fresh"),
                refused(UnreadyReason::QuotaExhausted, Some(NOW + 1_200)),
                NOW + 600,
            )
            .unwrap();

        let file = read_file(&store);
        let stale_key = &stale.0;
        let live_key = &live.0;
        assert!(file.get(stale_key).is_none());
        assert!(file[live_key]["models"].get("stay").is_some());
        assert!(file[live_key]["models"].get("fresh").is_some());
        assert!(file[live_key]["models"].get("expires").is_none());
        assert!(file[live_key]["provider_wide"].is_null());
    }

    #[test]
    fn record_preserves_an_invalid_store() {
        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::OpenAi, None);
        fs::write(store.path(), b"{").unwrap();

        assert!(store.record(&account, Some(MODEL), None, NOW).is_err());
        assert_eq!(fs::read(store.path()).unwrap(), b"{");
    }

    #[test]
    fn concurrent_recordings_keep_every_update() {
        let (_dir, store, _fixture) = new_store();
        let path = store.path().to_path_buf();
        let first = credential("concurrent-a");
        let second = credential("concurrent-b");
        let accounts = [
            account_key(&ProviderId::OpenAi, Some(&first)),
            account_key(&ProviderId::Anthropic, Some(&second)),
        ];

        std::thread::scope(|scope| {
            for (account, model) in accounts.iter().zip([MODEL, OTHER_MODEL]) {
                let recorder = RefusalStore::at(path.clone());
                scope.spawn(move || {
                    recorder
                        .record(
                            account,
                            Some(model),
                            refused(UnreadyReason::NoBalance, None),
                            NOW,
                        )
                        .unwrap();
                });
            }
        });

        let file = read_file(&store);
        assert_eq!(
            avail(&store, &accounts[0], MODEL),
            Some(UnreadyReason::NoBalance)
        );
        assert_eq!(
            avail(&store, &accounts[1], OTHER_MODEL),
            Some(UnreadyReason::NoBalance)
        );
        assert_eq!(
            file[&accounts[0].0]["models"][MODEL]["reason"],
            "no_balance"
        );
        assert_eq!(
            file[&accounts[1].0]["models"][OTHER_MODEL]["reason"],
            "no_balance"
        );
    }

    #[test]
    fn the_store_file_never_contains_the_credential() {
        let (_dir, store, _fixture) = new_store();
        let secret = "super-secret-credential";
        let account = account_key(&ProviderId::OpenAi, Some(&credential(secret)));
        write(
            &store,
            &account,
            Some(MODEL),
            refused(UnreadyReason::QuotaExhausted, None),
        );

        let bytes = fs::read(store.path()).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(
            !text.contains(secret),
            "store leaked the credential: {text}"
        );
        let fingerprint = format!("{:x}", Sha256::digest(secret.as_bytes()));
        assert_eq!(fingerprint.len(), 64);
        assert!(
            text.contains(&fingerprint),
            "store missed the fingerprint: {text}"
        );
        let stored = &read_file(&store)[&account.0]["models"][MODEL];
        assert_eq!(stored["reason"], "quota_exhausted");
        assert!(stored["model"].is_string());
    }

    #[test]
    fn a_store_without_data_reports_no_refusal() {
        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::OpenAi, None);
        assert!(!store.path().exists());
        assert_eq!(avail(&store, &account, MODEL), None);
        assert_eq!(store.availability(&account, MODEL, 0), None);
        assert_eq!(store.availability(&account, MODEL, i64::MAX), None);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_store_aborts_the_update_instead_of_replacing_it() {
        use std::os::unix::fs::PermissionsExt;

        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::OpenAi, None);
        write(
            &store,
            &account,
            Some(MODEL),
            refused(UnreadyReason::QuotaExhausted, None),
        );
        let before = fs::read(store.path()).unwrap();

        let mut permissions = fs::metadata(store.path()).unwrap().permissions();
        permissions.set_mode(0o000);
        fs::set_permissions(store.path(), permissions.clone()).unwrap();

        // An unreadable store must fail before merging, regardless of the
        // effective uid: root reads 0o000 through DAC_OVERRIDE.
        let attempt = store.record(
            &account,
            Some(OTHER_MODEL),
            refused(UnreadyReason::NoBalance, None),
            NOW,
        );
        let error = attempt.expect_err("an unreadable store must fail before merging");
        assert!(
            error
                .root_cause()
                .downcast_ref::<io::Error>()
                .is_some_and(|io| matches!(
                    io.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                )),
            "unexpected error: {error:?}"
        );

        permissions.set_mode(0o644);
        fs::set_permissions(store.path(), permissions).unwrap();
        assert_eq!(fs::read(store.path()).unwrap(), before);
        assert_eq!(
            avail(&store, &account, MODEL),
            Some(UnreadyReason::QuotaExhausted)
        );
        assert_eq!(avail(&store, &account, OTHER_MODEL), None);
    }
}
