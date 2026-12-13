//! Real-turn account refusals. No credentials or provider bodies are persisted.
use super::{ModelRoute, NativeCliStatus, ProviderConfig, ProviderEnv, ProviderId, ReadyModel};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, path::PathBuf};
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Availability {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unready_reason: Option<UnreadyReason>,
    /// Unix seconds, only supplied when the provider reported a reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_again_at: Option<u64>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Refusal {
    model: Option<String>,
    availability: Availability,
    expires_at: u64,
}
pub fn account_key(provider: &str, credential: &str) -> String {
    format!("{:x}", Sha256::digest(format!("{provider}\0{credential}")))
}
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub struct RefusalStore {
    path: PathBuf,
    entries: BTreeMap<String, Vec<Refusal>>,
}
impl RefusalStore {
    pub fn open(path: PathBuf) -> io::Result<Self> {
        let entries = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e),
        };
        Ok(Self { path, entries })
    }
    pub fn current() -> Option<Self> {
        Self::open(super::default_config_dir()?.join("provider-refusals.json")).ok()
    }
    pub fn availability(&self, key: &str, model: &str, now: u64) -> Availability {
        let model = model.replace("claude-code-", "claude-");
        self.entries
            .get(key)
            .into_iter()
            .flatten()
            .filter(|r| r.expires_at > now)
            .filter(|r| r.model.is_none() || r.model.as_deref() == Some(model.as_str()))
            .min_by_key(|r| r.model.is_some())
            .map(|r| r.availability.clone())
            .unwrap_or_default()
    }
    /// `None` means a completed successful response. Clear account-wide and
    /// this model's refusals, not a different model's entitlement failure.
    pub fn record(
        &self,
        key: &str,
        model: &str,
        refusal: Option<(UnreadyReason, bool, Option<u64>)>,
        now: u64,
    ) -> io::Result<()> {
        let guard = super::lock_auth_file(&self.path)?;
        let mut fresh = Self::open(self.path.clone())?;
        fresh.entries.retain(|_, rows| {
            rows.retain(|r| r.expires_at > now);
            !rows.is_empty()
        });
        let rows = fresh.entries.entry(key.into()).or_default();
        let model = model.replace("claude-code-", "claude-");
        if let Some((reason, model_specific, reset)) = refusal {
            let scope = model_specific.then_some(model);
            rows.retain(|r| r.model != scope);
            let expires_at = reset.unwrap_or(u64::MAX).min(now.saturating_add(6 * 3600));
            rows.push(Refusal {
                model: scope,
                availability: Availability {
                    unready_reason: Some(reason),
                    ready_again_at: reset.map(|_| expires_at),
                },
                expires_at,
            });
        } else {
            let before = rows.len();
            rows.retain(|r| r.model.as_ref().is_some_and(|m| m != &model));
            if rows.len() == before {
                return Ok(());
            }
        }
        guard
            .publish(&serde_json::to_vec(&fresh.entries)?)
            .map_err(|_| io::Error::other("refusal publication failed"))
    }
}
pub(crate) fn refused(config: &ProviderConfig) -> bool {
    let (Some(credential), Some(store)) = (&config.credential, RefusalStore::current()) else {
        return false;
    };
    let provider = config.selection.provider.as_str();
    let key = account_key(provider, credential.secret.expose());
    let status = store.availability(&key, &config.selection.model, now_secs());
    status.unready_reason.is_some()
}
/// Apply one real-turn refusal snapshot to baseline catalog readiness.
pub fn apply_catalog_readiness(
    env: &ProviderEnv,
    models: &mut [ReadyModel],
    routes: &mut [ModelRoute],
) {
    let store = RefusalStore::current();
    let mut keys = BTreeMap::new();
    let now = now_secs();
    let models = models.iter_mut().map(|m| {
        let r = &m.model;
        (&r.provider, &r.id, &mut m.ready, &mut m.availability)
    });
    let routes = routes
        .iter_mut()
        .map(|r| (&r.provider, &r.model_id, &mut r.ready, &mut r.availability));
    for (provider, model, ready, availability) in models.chain(routes) {
        let (key, missing) = keys.entry(provider).or_insert_with(|| {
            use ProviderId::*;
            // Canonical names differ from the enum's kebab-case serde names here.
            let id = match provider.as_str() {
                "deepseek" => DeepSeek,
                "openai" => OpenAi,
                "openai-codex" => OpenAiCodex,
                "openai-chatgpt" => OpenAiChatGpt,
                "minimax" => MiniMax,
                _ => match serde_json::from_value(serde_json::json!(provider)) {
                    Ok(id) => id,
                    Err(_) => return (None, None),
                },
            };
            let credential = super::resolve_credential(env, &id).ok().flatten();
            let key = credential.map(|c| account_key(provider, c.secret.expose()));
            use UnreadyReason::*;
            let missing = match id {
                ProviderId::Grok | ProviderId::Cursor | ProviderId::Antigravity => Some(
                    match super::native_cli::native_cli_status_with(&id, &env.vars) {
                        NativeCliStatus::Unauthenticated => Unauthenticated,
                        _ => CliUnavailable,
                    },
                ),
                ProviderId::OpenAiChatGpt if key.is_some() => Some(NoSubscription),
                _ if id.requires_credential() => Some(NoCredential),
                _ => None,
            };
            (key, missing)
        });
        let wire_id = model
            .strip_prefix(provider.as_str())
            .and_then(|m| m.strip_prefix('/'))
            .unwrap_or(model);
        *availability = key
            .as_ref()
            .and_then(|key| Some(store.as_ref()?.availability(key, wire_id, now)))
            .unwrap_or_default();
        if availability.unready_reason.is_some() {
            *ready = false;
        } else if !*ready {
            availability.unready_reason = *missing;
        }
    }
}
pub fn observe(
    provider: &str,
    credential: &str,
    model: &str,
    refusal: Option<(&str, bool, Option<u64>)>,
) -> io::Result<()> {
    let store =
        RefusalStore::current().ok_or_else(|| io::Error::other("refusal store unavailable"))?;
    let refusal = refusal
        .map(|(reason, scoped, reset)| {
            serde_json::from_value(serde_json::json!(reason)).map(|reason| (reason, scoped, reset))
        })
        .transpose()?;
    let key = account_key(provider, credential);
    store.record(&key, model, refusal, now_secs())
}
#[cfg(test)]
mod tests {
    use super::*;
    use UnreadyReason::*;
    #[test]
    fn success_without_applicable_refusal_does_not_publish() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refusals.json");
        let store = RefusalStore::open(path.clone()).unwrap();
        let record = |model, refusal| store.record("key", model, refusal, 100).unwrap();
        record("a", None);
        assert!(!path.exists());
        record("b", Some((NoSubscription, true, None)));
        let file = std::fs::File::open(&path).unwrap();
        file.set_modified(std::time::UNIX_EPOCH).unwrap();
        let before = file.metadata().unwrap().modified().unwrap();
        record("a", None);
        let after = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(after, before);
        record("b", None);
        let fresh = RefusalStore::open(path).unwrap();
        assert_eq!(fresh.availability("key", "b", 100), Availability::default());
    }
    #[test]
    fn reset_six_hour_cap_and_provider_credential_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("refusals.json");
        let key = account_key("kimi-coding", "key");
        for (reason, reset, expires) in [
            (QuotaExhausted, Some(200), 200),
            (NoSubscription, None, 21700),
            (QuotaExhausted, Some(30000), 21700),
        ] {
            let store = RefusalStore::open(path.clone()).unwrap();
            store
                .record(&key, "k3", Some((reason, false, reset)), 100)
                .unwrap();
            let store = RefusalStore::open(path.clone()).unwrap();
            let status = |key: &str, now| store.availability(key, "k4", now);
            assert_eq!(status(&key, expires - 1).unready_reason, Some(reason));
            assert_eq!(
                status(&key, expires - 1).ready_again_at,
                reset.map(|_| expires)
            );
            assert_eq!(status(&key, expires), Availability::default());
            let other = account_key("kimi", "key");
            assert_eq!(status(&other, 101), Availability::default());
        }
    }
}
