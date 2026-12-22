//! Persisted provider and model refusals scoped to an observed credential.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    auth_file::lock_auth_file, mesh_wire_model, resolve_credential, resolve_model_selection,
    ModelRoute, ModelSelection, ProviderConfig, ProviderEnv, ProviderId, ReadyModel, SecretString,
};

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
    /// A rate limit that survived the whole retry loop; cools briefly.
    RateLimited,
    CliUnavailable,
    LoginHubUnavailable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadyDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unready_reason: Option<UnreadyReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_again_at: Option<i64>,
}

impl From<UnreadyReason> for UnreadyDetails {
    fn from(reason: UnreadyReason) -> Self {
        Self {
            unready_reason: Some(reason),
            ready_again_at: None,
        }
    }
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
        self.projection_at(now)
            .lookup(account, model)
            .map(|refusal| refusal.reason)
    }

    fn projection_at(&self, now: i64) -> RefusalProjection {
        let refusals = fs::read(self.path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        RefusalProjection { refusals, now }
    }

    /// Take one passive snapshot for an entire readiness response.
    pub fn projection(&self) -> RefusalProjection {
        self.projection_at(crate::unix_epoch_secs())
    }
}

pub struct RefusalProjection {
    refusals: Refusals,
    now: i64,
}

impl RefusalProjection {
    pub(crate) fn for_env(env: &ProviderEnv) -> Self {
        let dir = crate::config_dir_from(
            env.get("OCEAN_CONFIG_DIR").map(std::ffi::OsStr::new),
            env.get("XDG_CONFIG_HOME").map(std::ffi::OsStr::new),
            env.get("HOME").map(std::ffi::OsStr::new),
            env.get("USERPROFILE").map(std::ffi::OsStr::new),
        )
        .unwrap_or_else(|| PathBuf::from(".ocean-rs"));
        RefusalStore::in_config_dir(&dir).projection()
    }

    fn lookup(&self, account: &RefusalAccount, model: &str) -> Option<&StoredRefusal> {
        let scopes = self.refusals.get(&account.0)?;
        scopes
            .provider_wide
            .iter()
            .chain(scopes.models.get(model))
            .find(|refusal| self.now < refusal.ready_again_at)
    }

    fn lookup_selection(
        &self,
        account: &RefusalAccount,
        selection: &ModelSelection,
    ) -> Option<UnreadyDetails> {
        let model = selection.model.as_str();
        // Match the protocol model ids used by the observer.
        let claude;
        let wire_model = match selection.provider {
            // Kimi Coding sends the selected id verbatim (see
            // `Model::kimi_coding_k3` in ocean-agent); the resolver has already
            // turned aliases such as `kimi-coding` into the wire id.
            ProviderId::Mesh => mesh_wire_model(model),
            ProviderId::ClaudeCode => {
                claude = model.replacen("claude-code-", "claude-", 1);
                &claude
            }
            _ => model,
        };
        self.lookup(account, wire_model)
            .map(|refusal| UnreadyDetails {
                unready_reason: Some(refusal.reason),
                ready_again_at: Some(refusal.ready_again_at),
            })
    }

    pub(crate) fn for_config(&self, config: &ProviderConfig) -> Option<UnreadyDetails> {
        if self.refusals.is_empty() {
            return None;
        }
        let account = account_key(
            &config.selection.provider,
            config.credential.as_ref().map(|cred| &cred.secret),
        );
        self.lookup_selection(&account, &config.selection)
    }

    /// Overlay remembered availability on rows with established configuration readiness.
    pub fn apply_catalog(
        &self,
        env: &ProviderEnv,
        models: &mut [ReadyModel],
        routes: &mut [ModelRoute],
    ) {
        if self.refusals.is_empty() {
            return;
        }
        let mut probe = env.clone();
        probe.vars.remove("OCEAN_PROVIDER");
        let mut accounts = BTreeMap::new();
        let mut apply = |spec: String, ready: &mut bool, details: &mut UnreadyDetails| {
            if !*ready {
                return;
            }
            probe.vars.insert("OCEAN_MODEL".into(), spec);
            let Ok(selection) = resolve_model_selection(&probe) else {
                return;
            };
            let provider = &selection.provider;
            let account = accounts.entry(provider.as_str()).or_insert_with(|| {
                let credential = resolve_credential(env, provider).ok()?;
                if provider.requires_credential() && credential.is_none() {
                    return None;
                }
                Some(account_key(
                    provider,
                    credential.as_ref().map(|cred| &cred.secret),
                ))
            });
            if let Some(refusal) = account
                .as_ref()
                .and_then(|key| self.lookup_selection(key, &selection))
            {
                *ready = false;
                *details = refusal;
            }
        };
        for model in models {
            let id = &model.model.id;
            let spec = if id.starts_with(&format!("{}/", model.model.provider)) {
                id.clone()
            } else {
                format!("{}/{id}", model.model.provider)
            };
            apply(spec, &mut model.ready, &mut model.unready);
        }
        for route in routes {
            apply(route.id.clone(), &mut route.ready, &mut route.unready);
        }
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
    use crate::{CredentialKind, CredentialSource, ResolvedCredential};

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

    fn env_with(key: &str, dir: &Path) -> ProviderEnv {
        ProviderEnv {
            vars: [(key.to_owned(), dir.to_string_lossy().into_owned())]
                .into_iter()
                .collect(),
            ..ProviderEnv::default()
        }
    }

    fn provider_config(provider: ProviderId, model: &str, secret: Option<&str>) -> ProviderConfig {
        ProviderConfig {
            selection: ModelSelection {
                provider,
                model: model.to_owned(),
                base_url: String::new(),
                context_window: 0,
                max_output_tokens: 0,
            },
            credential: secret.map(|value| ResolvedCredential {
                secret: credential(value),
                source: CredentialSource::Env {
                    name: "OCEAN_TEST_KEY".to_owned(),
                },
                kind: CredentialKind::ApiKey,
            }),
            hub: None,
            account_id: None,
        }
    }

    fn record_current_refusal(store: &RefusalStore, account: &RefusalAccount) {
        store
            .record(
                account,
                Some(MODEL),
                refused(UnreadyReason::QuotaExhausted, None),
                crate::unix_epoch_secs(),
            )
            .unwrap();
    }

    #[test]
    fn projection_for_env_reads_ocean_config_dir() {
        let dir = tempfile::tempdir().unwrap();
        let store = RefusalStore::in_config_dir(dir.path());
        let account = account_key(&ProviderId::OpenAi, Some(&credential("abc")));
        record_current_refusal(&store, &account);

        let projection = RefusalProjection::for_env(&env_with("OCEAN_CONFIG_DIR", dir.path()));

        assert_eq!(
            projection.lookup(&account, MODEL).map(|item| item.reason),
            Some(UnreadyReason::QuotaExhausted)
        );
    }

    #[test]
    fn projection_for_env_prefers_empty_ocean_config_dir_over_home() {
        let empty = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let store = RefusalStore::in_config_dir(&home.path().join(".config/ocean-rs"));
        let account = account_key(&ProviderId::OpenAi, Some(&credential("abc")));
        record_current_refusal(&store, &account);
        let mut env = env_with("OCEAN_CONFIG_DIR", empty.path());
        env.vars.insert(
            "HOME".to_owned(),
            home.path().to_string_lossy().into_owned(),
        );

        let projection = RefusalProjection::for_env(&env);

        assert!(projection.lookup(&account, MODEL).is_none());
    }

    #[test]
    fn projection_for_env_is_empty_without_a_refusal_file() {
        let dir = tempfile::tempdir().unwrap();
        let account = account_key(&ProviderId::OpenAi, Some(&credential("abc")));

        let projection = RefusalProjection::for_env(&env_with("OCEAN_CONFIG_DIR", dir.path()));

        assert!(projection.lookup(&account, MODEL).is_none());
    }

    #[test]
    fn projection_for_config_is_none_without_refusals() {
        let (_dir, store, _fixture) = new_store();
        let config = provider_config(ProviderId::OpenAi, MODEL, Some("abc"));

        assert!(store.projection_at(NOW).for_config(&config).is_none());
    }

    #[test]
    fn projection_for_config_surfaces_a_recorded_refusal() {
        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::OpenAi, Some(&credential("abc")));
        write(
            &store,
            &account,
            Some(MODEL),
            refused(UnreadyReason::QuotaExhausted, Some(NOW + 100)),
        );

        let details = store.projection_at(NOW).for_config(&provider_config(
            ProviderId::OpenAi,
            MODEL,
            Some("abc"),
        ));

        assert_eq!(
            details,
            Some(UnreadyDetails {
                unready_reason: Some(UnreadyReason::QuotaExhausted),
                ready_again_at: Some(NOW + 100),
            })
        );
    }

    #[test]
    fn projection_for_config_ignores_other_credentials_and_models() {
        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::OpenAi, Some(&credential("abc")));
        write(
            &store,
            &account,
            Some(MODEL),
            refused(UnreadyReason::QuotaExhausted, Some(NOW + 100)),
        );

        assert!(store
            .projection_at(NOW)
            .for_config(&provider_config(ProviderId::OpenAi, MODEL, Some("xyz")))
            .is_none());
        assert!(store
            .projection_at(NOW)
            .for_config(&provider_config(
                ProviderId::OpenAi,
                OTHER_MODEL,
                Some("abc")
            ))
            .is_none());
    }

    #[test]
    fn a_kimi_coding_refusal_matches_the_selected_model_verbatim() {
        // The Kimi Coding observer records the selected id (for example
        // `k3.1-pro-highspeed`); a lookup must not translate it to a retired
        // wire id such as `k3`.
        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::KimiCoding, Some(&credential("abc")));
        write(
            &store,
            &account,
            Some("k3.1-pro-highspeed"),
            refused(UnreadyReason::QuotaExhausted, Some(NOW + 100)),
        );

        let details = store.projection_at(NOW).for_config(&provider_config(
            ProviderId::KimiCoding,
            "k3.1-pro-highspeed",
            Some("abc"),
        ));

        assert_eq!(
            details,
            Some(UnreadyDetails {
                unready_reason: Some(UnreadyReason::QuotaExhausted),
                ready_again_at: Some(NOW + 100),
            })
        );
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
    fn concurrent_recordings_keep_every_update() {
        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::OpenAi, None);
        let start = std::sync::Barrier::new(2);

        std::thread::scope(|scope| {
            for model in [MODEL, OTHER_MODEL] {
                let writer = RefusalStore::at(store.path());
                let account = &account;
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    write(
                        &writer,
                        account,
                        Some(model),
                        refused(UnreadyReason::QuotaExhausted, None),
                    );
                });
            }
        });

        for model in [MODEL, OTHER_MODEL] {
            assert_eq!(
                avail(&store, &account, model),
                Some(UnreadyReason::QuotaExhausted)
            );
        }
    }

    #[test]
    fn the_store_file_never_contains_the_credential() {
        let (_dir, store, _fixture) = new_store();
        let secret = "refusal-fixture-secret";
        let account = account_key(&ProviderId::OpenAi, Some(&credential(secret)));
        write(
            &store,
            &account,
            Some(MODEL),
            refused(UnreadyReason::QuotaExhausted, None),
        );

        let raw = fs::read_to_string(store.path()).unwrap();
        assert!(!raw.contains(secret));
        let key = "openai:96007eacfcc3e0b43d055c7cd52ad40459fac3e9316be9f9e888bd4d2386fa00";
        assert_eq!(
            read_file(&store)[key]["models"][MODEL]["reason"],
            "quota_exhausted"
        );
    }

    #[test]
    fn a_store_without_data_reports_no_refusal() {
        let (_dir, store, _fixture) = new_store();
        let account = account_key(&ProviderId::OpenAi, None);
        assert!(!store.path().exists());
        assert_eq!(avail(&store, &account, MODEL), None);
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

        fs::set_permissions(store.path(), fs::Permissions::from_mode(0o000)).unwrap();
        // Privileged Unix processes may still be able to read a mode-000 file.
        if fs::File::open(store.path()).is_ok() {
            fs::set_permissions(store.path(), fs::Permissions::from_mode(0o644)).unwrap();
            return;
        }
        let update = store.record(&account, Some(MODEL), None, NOW);
        fs::set_permissions(store.path(), fs::Permissions::from_mode(0o644)).unwrap();

        assert!(update.is_err());
        assert_eq!(fs::read(store.path()).unwrap(), before);
        assert_eq!(
            avail(&store, &account, MODEL),
            Some(UnreadyReason::QuotaExhausted)
        );
    }

    #[test]
    fn publishing_prunes_expired_entries_and_empty_accounts() {
        let (dir, store, _fixture) = new_store();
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

        drop(store);
        let reopened = RefusalStore::in_config_dir(dir.path());
        reopened
            .record(
                &live,
                Some("fresh"),
                refused(UnreadyReason::QuotaExhausted, Some(NOW + 1_200)),
                NOW + 600,
            )
            .unwrap();

        let file = read_file(&reopened);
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
}
