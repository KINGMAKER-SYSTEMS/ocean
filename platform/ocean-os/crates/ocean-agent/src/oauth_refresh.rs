//! Keep Ocean OAuth blocks and the borrowed Claude CLI file login fresh.
//!
//! Ocean previously only *read* OAuth tokens that external CLIs (Claude Code,
//! Codex) wrote — an expired block resolved to "missing credential" and the
//! turn hard-failed until the user re-logged-in elsewhere. This module runs at
//! the top of the turn path, and for a readiness check that finds no
//! credential: for each known refreshable block in **Ocean's
//! own** `auth.json` (never `~/.codex/auth.json`) that
//! is expired or expiring inside the margin, it exchanges the refresh token at
//! the issuer's public-client token endpoint and rewrites the block atomically
//! (temp file + rename in the same directory — a crash never corrupts the
//! file other CLIs may share).
//!
//! Failure is graceful and rate-limited: a failed refresh logs, starts a
//! per-block cooldown (no hammering the endpoint every turn), and leaves
//! behavior exactly as pre-refresh (expired → missing credential).
//! Network responses are merged only into the unchanged block they refreshed,
//! after a fresh read under shared custody. No response body is logged.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use std::{io, path::Path};

use ocean_providers::{HealthStore, ProviderEnv};
use serde_json::Value;

/// Refresh when a token expires within this margin — covers the whole turn so
/// a token can't expire mid-run.
const EXPIRY_MARGIN_SECS: i64 = 300;
/// After a failed refresh, don't retry that block for this long.
const FAILURE_COOLDOWN: Duration = Duration::from_secs(60);

/// One refreshable block: where it lives in auth.json and how to refresh it.
struct RefreshableBlock {
    /// Top-level key in auth.json.
    block: &'static str,
    /// Env var overriding the token endpoint (tests, region overrides).
    endpoint_env: &'static str,
    default_endpoint: &'static str,
    /// Env var overriding the OAuth client id.
    client_id_env: &'static str,
    /// The issuer's public-client id (the same one the vendor CLI itself
    /// embeds; refreshing the user's own tokens with it is the intended flow).
    default_client_id: &'static str,
}

const BLOCKS: &[RefreshableBlock] = &[
    RefreshableBlock {
        block: "claude-code",
        endpoint_env: "OCEAN_OAUTH_ANTHROPIC_TOKEN_URL",
        default_endpoint: "https://console.anthropic.com/v1/oauth/token",
        client_id_env: "OCEAN_OAUTH_ANTHROPIC_CLIENT_ID",
        default_client_id: "9d1c250a-e61b-44d9-88ed-5944d1962f5e",
    },
    RefreshableBlock {
        block: "anthropic-oauth",
        endpoint_env: "OCEAN_OAUTH_ANTHROPIC_TOKEN_URL",
        default_endpoint: "https://console.anthropic.com/v1/oauth/token",
        client_id_env: "OCEAN_OAUTH_ANTHROPIC_CLIENT_ID",
        default_client_id: "9d1c250a-e61b-44d9-88ed-5944d1962f5e",
    },
    RefreshableBlock {
        block: "openai-codex",
        endpoint_env: "OCEAN_OAUTH_OPENAI_TOKEN_URL",
        default_endpoint: "https://auth.openai.com/oauth/token",
        client_id_env: "OCEAN_OAUTH_OPENAI_CLIENT_ID",
        default_client_id: "app_EMoamEEZ73f0CkXaXp7hrann",
    },
    RefreshableBlock {
        block: "openai-chatgpt",
        endpoint_env: "OCEAN_OAUTH_CHATGPT_TOKEN_URL",
        default_endpoint: "https://auth.openai.com/api/accounts/oauth/token",
        client_id_env: "OCEAN_OAUTH_CHATGPT_CLIENT_ID",
        default_client_id: "",
    },
];

/// The auth.json blocks that can hold the login of `provider`.
pub(crate) fn login_blocks(provider: &ocean_providers::ProviderId) -> &'static [&'static str] {
    use ocean_providers::ProviderId;
    match provider {
        ProviderId::ClaudeCode => &["claude-code", "anthropic-oauth"],
        ProviderId::OpenAiCodex => &["openai-codex"],
        ProviderId::OpenAiChatGpt => &["openai-chatgpt"],
        _ => &[],
    }
}

/// Single-flight + per-block failure cooldowns. One global refresh pass runs
/// at a time (concurrent turns don't race the file or double-spend a rotating
/// refresh token); failed blocks are skipped until their cooldown lapses.
struct RefreshState {
    cooldowns: HashMap<String, Instant>,
}

fn state() -> &'static tokio::sync::Mutex<RefreshState> {
    static STATE: OnceLock<tokio::sync::Mutex<RefreshState>> = OnceLock::new();
    STATE.get_or_init(|| {
        tokio::sync::Mutex::new(RefreshState {
            cooldowns: HashMap::new(),
        })
    })
}

const REFRESH_CALL_DEADLINE: Duration = Duration::from_secs(20);

/// Refresh every expiring refreshable block of `env`'s auth file. Cheap no-op when
/// the file is absent or every block is fresh. Never returns an error — a
/// refresh failure degrades to today's behavior (expired block → missing
/// credential) with a warning and a cooldown.
pub async fn ensure_fresh(env: &ProviderEnv) {
    ensure_fresh_blocks(env, None).await;
}

/// Refresh one provider block before callers that need fresh provider-specific
/// metadata (for example the account model catalog) resolve its access token.
pub async fn ensure_provider_fresh(env: &ProviderEnv, provider_block: &str) {
    ensure_fresh_blocks(env, Some(provider_block)).await;
}

async fn ensure_fresh_blocks(env: &ProviderEnv, provider_block: Option<&str>) {
    let Some(auth_file) = &env.auth_file else {
        return;
    };
    let Ok(mut guard) = state().try_lock() else {
        tracing::debug!("OAuth refresh in flight; proceeding with on-disk credentials");
        return;
    };

    let path = auth_file.clone();
    let Ok(Ok(raw)) = tokio::task::spawn_blocking(move || std::fs::read_to_string(path)).await
    else {
        return;
    };
    let Ok(json) = serde_json::from_str::<Value>(&raw) else {
        return; // malformed file: resolution will surface it; don't touch
    };

    let mut refreshed = Vec::new();
    let targets: Vec<(&'static RefreshableBlock, String)> = refreshable_blocks(provider_block)
        .into_iter()
        .flat_map(|def| {
            block_and_backups(&json, def.block)
                .into_iter()
                .map(move |key| (def, key))
        })
        .collect();
    for (def, key) in targets {
        let Some((refresh, needs)) = block_needs_refresh(&json, &key) else {
            continue;
        };
        if !needs {
            continue;
        }
        if let Some(until) = guard.cooldowns.get(&key) {
            if until.elapsed() < FAILURE_COOLDOWN {
                continue;
            }
        }
        let endpoint =
            std::env::var(def.endpoint_env).unwrap_or_else(|_| def.default_endpoint.to_string());
        let issued_client_id = json
            .get(&key)
            .and_then(|block| block.get("client_id"))
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty());
        let client_id = issued_client_id.map(str::to_owned).unwrap_or_else(|| {
            std::env::var(def.client_id_env).unwrap_or_else(|_| def.default_client_id.to_string())
        });
        if client_id.is_empty() {
            continue;
        }
        let exchange = async {
            if def.block == "openai-chatgpt" {
                ocean_protocol::oauth::refresh_token_with_resource(
                    &endpoint,
                    &client_id,
                    &refresh,
                    "https://api.openai.com/v1",
                )
                .await
            } else {
                ocean_protocol::oauth::refresh_token(&endpoint, &client_id, &refresh).await
            }
        };
        let result = tokio::time::timeout(REFRESH_CALL_DEADLINE, exchange)
            .await
            .unwrap_or_else(|_| {
                Err(ocean_protocol::Error::InvalidResponse(
                    "token refresh exceeded its deadline".into(),
                ))
            });
        match result {
            Ok(fresh) => {
                refreshed.push(Refreshed {
                    expected_block: json.get(&key).expect("block existed above").clone(),
                    block: key,
                    used_refresh: refresh,
                    access: fresh.access_token,
                    refresh: fresh.refresh_token,
                    id_token: fresh.id_token,
                    scope: fresh.scope,
                    expires_ms: fresh
                        .expires_in_secs
                        .map(|secs| (unix_secs() + secs) * 1_000),
                });
            }
            Err(e) => {
                guard.cooldowns.insert(key.clone(), Instant::now());
                let (class, status) = refresh_error_class(&e);
                tracing::warn!(
                    block = %key,
                    class,
                    status,
                    "OAuth refresh failed; leaving block as-is (60s cooldown)"
                );
            }
        }
    }

    if refreshed.is_empty() {
        return;
    }
    let attempted: Vec<String> = refreshed.iter().map(|item| item.block.clone()).collect();
    let path = auth_file.clone();
    let health = HealthStore::for_env(env);
    // File-lock contention must not park a Tokio worker. The refresh singleflight
    // remains held, but filesystem custody never crosses a network call/await.
    let merged = tokio::task::spawn_blocking(move || {
        let applied = merge_refreshed(&path, &refreshed)?;
        for item in refreshed.iter().filter(|it| applied.contains(&it.block)) {
            if let Some(old) = item.expected_block["access"].as_str() {
                keep_health(&health, old, &item.access);
            }
        }
        Ok::<_, MergeFailure>(applied)
    });
    match merged.await {
        Ok(Ok(applied)) => {
            for block in &attempted {
                guard.cooldowns.remove(block);
            }
            for block in applied {
                tracing::info!(block = %block, "persisted refreshed OAuth token");
            }
        }
        result => {
            for block in attempted {
                guard.cooldowns.insert(block, Instant::now());
            }
            match result {
                Ok(Err(error)) => tracing::warn!(
                    class = error.class(),
                    published = error.published(),
                    "OAuth refresh persistence unconfirmed (60s cooldown)"
                ),
                Err(_) => tracing::warn!(
                    class = "storage_worker",
                    "OAuth refresh persistence unconfirmed (60s cooldown)"
                ),
                Ok(Ok(_)) => unreachable!(),
            }
        }
    }
}

/// A renewed token is still the same login, so its limits go on.
fn keep_health(health: &HealthStore, old: &str, new: &str) {
    if let Err(error) = health.renewed(old, new, unix_secs()) {
        tracing::warn!(%error, "the limits of a renewed login are not known any more");
    }
}

/// Renew the borrowed Claude CLI file login before resolving readiness or
/// selecting a turn route. Wait for any in-flight renewal of the same login.
pub async fn ensure_native_claude_fresh(env: ProviderEnv) {
    use futures::FutureExt;
    type Flight = futures::future::Shared<futures::future::BoxFuture<'static, Option<Instant>>>;
    static FLIGHTS: OnceLock<std::sync::Mutex<HashMap<std::path::PathBuf, Flight>>> =
        OnceLock::new();
    let probe_env = env.clone();
    let Ok(Some(login)) = tokio::task::spawn_blocking(move || {
        ocean_providers::native_claude_refresh(&probe_env, EXPIRY_MARGIN_SECS)
    })
    .await
    else {
        return;
    };
    let key = login.path().to_path_buf();
    let done = {
        let mut flights = FLIGHTS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Share only this resolved file's in-flight exchange or failure cooldown.
        if let Some(flight) = flights.get(&key).filter(|f| {
            f.peek()
                .is_none_or(|failed| failed.is_some_and(|at| at.elapsed() < FAILURE_COOLDOWN))
        }) {
            flight.clone()
        } else {
            // JoinHandle detaches when a waiter is dropped: publication survives cancellation.
            let flight = tokio::spawn(renew_native_claude(env, key.clone()))
                .map(|result| (!result.unwrap_or(false)).then(Instant::now))
                .boxed()
                .shared();
            flights.insert(key, flight.clone());
            flight
        }
    };
    let _ = done.await;
}

async fn renew_native_claude(env: ProviderEnv, key: std::path::PathBuf) -> bool {
    let health = HealthStore::for_env(&env);
    let endpoint = env
        .get("OCEAN_OAUTH_ANTHROPIC_TOKEN_URL")
        .unwrap_or(BLOCKS[0].default_endpoint)
        .to_owned();
    let client_id = env
        .get("OCEAN_OAUTH_ANTHROPIC_CLIENT_ID")
        .unwrap_or(BLOCKS[0].default_client_id)
        .to_owned();
    let Ok(Some(login)) = tokio::task::spawn_blocking(move || {
        ocean_providers::native_claude_refresh(&env, EXPIRY_MARGIN_SECS)
    })
    .await
    else {
        return true;
    };
    if login.path() != key {
        // Profile link changed during discovery.
        return true;
    }
    let result = tokio::time::timeout(
        REFRESH_CALL_DEADLINE,
        ocean_protocol::oauth::refresh_token(&endpoint, &client_id, login.refresh_token()),
    )
    .await
    .unwrap_or_else(|_| {
        Err(ocean_protocol::Error::InvalidResponse(
            "refresh deadline".into(),
        ))
    });
    let fresh = match result {
        Ok(fresh) => fresh,
        Err(error) => {
            let (class, status) = refresh_error_class(&error);
            tracing::warn!(
                credential_source = "claude_code_cli_auth_file",
                class,
                status,
                "borrowed Claude login refresh failed (60s cooldown)"
            );
            return false;
        }
    };
    let Some(expires_ms) = fresh
        .expires_in_secs
        .filter(|secs| *secs > 0)
        .and_then(|secs| unix_secs().checked_add(secs))
        .and_then(|secs| secs.checked_mul(1000))
    else {
        return false;
    };
    let published = tokio::task::spawn_blocking(move || {
        let old = login.access_token().map(str::to_owned);
        let published = login.publish(
            &fresh.access_token,
            fresh.refresh_token.as_deref(),
            expires_ms,
            fresh.scope.as_deref(),
        )?;
        if let Some(old) = old.filter(|_| published) {
            keep_health(&health, &old, &fresh.access_token);
        }
        anyhow::Ok(published)
    })
    .await;
    let durability_unconfirmed = matches!(&published, Ok(Err(error)) if error
        .downcast_ref::<ocean_providers::AuthFileWriteError>().is_some_and(|e| e.published()));
    if matches!(published, Ok(Ok(true))) || durability_unconfirmed {
        tracing::info!(
            credential_source = "claude_code_cli_auth_file",
            durability_unconfirmed,
            "renewed borrowed Claude login"
        );
        true
    } else {
        tracing::warn!(
            credential_source = "claude_code_cli_auth_file",
            "borrowed Claude login renewal not published (60s cooldown)"
        );
        false
    }
}

/// `block` itself plus its backup logins (`<block>#<label>`), present or not
/// for the primary so existing behavior is unchanged.
fn block_and_backups(json: &Value, block: &str) -> Vec<String> {
    let prefix = format!("{block}#");
    let mut keys = vec![block.to_string()];
    if let Some(map) = json.as_object() {
        keys.extend(
            map.keys()
                .filter(|key| {
                    key.strip_prefix(&prefix)
                        .is_some_and(|l| !l.trim().is_empty())
                })
                .cloned(),
        );
    }
    keys
}

fn refreshable_blocks(provider_block: Option<&str>) -> Vec<&'static RefreshableBlock> {
    BLOCKS
        .iter()
        .filter(move |def| provider_block.is_none_or(|block| def.block == block))
        .collect()
}

fn refresh_error_class(error: &ocean_protocol::Error) -> (&'static str, Option<u16>) {
    use ocean_protocol::Error;
    match error {
        Error::ProviderError { status, .. } => ("provider_status", Some(*status)),
        Error::Http(error) => ("transport", error.status().map(|status| status.as_u16())),
        Error::StreamDropped(_) => ("transport", None),
        Error::RetryExhausted { source, .. } => refresh_error_class(source),
        Error::InvalidResponse(_) => ("invalid_response", None),
        Error::Json(_) => ("invalid_json", None),
        Error::Cancelled => ("cancelled", None),
        Error::Io(_) => ("io", None),
        Error::MissingApiKey(_) => ("missing_credential", None),
        Error::UnsupportedProvider(_) => ("unsupported_provider", None),
        Error::Other(_) => ("other", None),
    }
}

// Deliberately not Debug: these fields contain credential material.
struct Refreshed {
    block: String,
    expected_block: Value,
    used_refresh: String,
    access: String,
    refresh: Option<String>,
    id_token: Option<String>,
    scope: Option<String>,
    expires_ms: Option<i64>,
}

#[derive(Debug)]
enum MergeFailure {
    Custody(io::ErrorKind),
    Read(io::ErrorKind),
    InvalidJson,
    Serialization,
    Publication(ocean_providers::AuthFileWriteError),
}

impl MergeFailure {
    fn class(&self) -> &'static str {
        match self {
            Self::Custody(io::ErrorKind::TimedOut) => "custody_timeout",
            Self::Custody(_) => "custody",
            Self::Read(io::ErrorKind::PermissionDenied) => "read_denied",
            Self::Read(_) => "read",
            Self::InvalidJson => "invalid_json",
            Self::Serialization => "serialization",
            Self::Publication(error) if error.published() => "directory_durability",
            Self::Publication(_) => "publication",
        }
    }

    fn published(&self) -> bool {
        matches!(self, Self::Publication(error) if error.published())
    }
}

/// Merge only responses whose entire original block is still present. Token
/// comparison alone cannot protect a newer login that reuses a refresh token.
fn merge_refreshed(auth_file: &Path, refreshed: &[Refreshed]) -> Result<Vec<String>, MergeFailure> {
    let guard = ocean_providers::lock_auth_file(auth_file)
        .map_err(|error| MergeFailure::Custody(error.kind()))?;
    let raw = match guard.read() {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(MergeFailure::Read(error.kind())),
    };
    let mut root: Value = serde_json::from_slice(&raw).map_err(|_| MergeFailure::InvalidJson)?;
    let map = root.as_object_mut().ok_or(MergeFailure::InvalidJson)?;
    let mut applied = Vec::new();
    for item in refreshed {
        let Some(current) = map.get_mut(&item.block) else {
            continue;
        };
        if current != &item.expected_block
            || current.get("type").and_then(Value::as_str) != Some("oauth")
            || current
                .get("refresh")
                .and_then(Value::as_str)
                .map(str::trim)
                != Some(item.used_refresh.as_str())
        {
            continue;
        }
        let Some(entry) = current.as_object_mut() else {
            continue;
        };
        entry.insert("access".into(), Value::String(item.access.clone()));
        if let Some(refresh) = &item.refresh {
            entry.insert("refresh".into(), Value::String(refresh.clone()));
        }
        if let Some(id_token) = &item.id_token {
            entry.insert("id_token".into(), Value::String(id_token.clone()));
        }
        if item.block == "openai-chatgpt" || item.block.starts_with("openai-chatgpt#") {
            if let Some(scope) = &item.scope {
                entry.insert(
                    "scopes".into(),
                    Value::Array(
                        scope
                            .split_whitespace()
                            .map(|scope| Value::String(scope.to_owned()))
                            .collect(),
                    ),
                );
            }
        }
        if let Some(expires) = item.expires_ms {
            entry.insert("expires".into(), Value::from(expires));
        }
        applied.push(item.block.clone());
    }
    if !applied.is_empty() {
        let bytes = serde_json::to_vec_pretty(&root).map_err(|_| MergeFailure::Serialization)?;
        guard.publish(&bytes).map_err(MergeFailure::Publication)?;
    }
    Ok(applied)
}

/// `Some((refresh_token, needs_refresh))` for an oauth block that HAS a
/// refresh token; `None` when the block is absent, non-oauth, or unrefreshable.
fn block_needs_refresh(json: &Value, block: &str) -> Option<(String, bool)> {
    let entry = json.get(block)?;
    if entry.get("type").and_then(Value::as_str) != Some("oauth") {
        return None;
    }
    let refresh = entry
        .get("refresh")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    // No known expiry → treat as fresh (nothing to gain by refreshing blind).
    let Some(expires) = entry.get("expires").and_then(Value::as_i64) else {
        return Some((refresh, false));
    };
    let expires_secs = if expires >= 1_000_000_000_000 {
        expires / 1_000
    } else {
        expires
    };
    Some((refresh, expires_secs <= unix_secs() + EXPIRY_MARGIN_SECS))
}

fn unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The auth file and the health file in one folder, as in production.
    fn env_of(auth_file: &Path) -> ProviderEnv {
        let config_dir = auth_file.parent().unwrap().display().to_string();
        ProviderEnv {
            vars: [("OCEAN_CONFIG_DIR".to_owned(), config_dir)].into(),
            auth_file: Some(auth_file.to_path_buf()),
            codex_auth_file: None,
        }
    }

    #[tokio::test]
    async fn in_flight_refresh_never_queues_other_turns() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("auth.json");
        std::fs::write(&path, "{}").unwrap();

        let _held = state().lock().await;
        tokio::time::timeout(Duration::from_millis(250), ensure_fresh(&env_of(&path)))
            .await
            .expect("a busy refresh must not delay another turn");
    }

    #[test]
    fn needs_refresh_only_for_expiring_oauth_blocks_with_refresh_tokens() {
        let far = (unix_secs() + 86_400) * 1_000;
        let soon = (unix_secs() + 60) * 1_000;
        let j = json!({
            "claude-code": { "type": "oauth", "access": "a", "refresh": "r", "expires": soon },
            "fresh": { "type": "oauth", "access": "a", "refresh": "r", "expires": far },
            "no-refresh": { "type": "oauth", "access": "a", "expires": 1 },
            "api-key-block": { "api_key": "k" }
        });
        assert_eq!(
            block_needs_refresh(&j, "claude-code").map(|(_, n)| n),
            Some(true),
            "expiring-within-margin block must refresh"
        );
        assert_eq!(
            block_needs_refresh(&j, "fresh").map(|(_, n)| n),
            Some(false),
            "fresh block must not refresh"
        );
        assert!(
            block_needs_refresh(&j, "no-refresh").is_none(),
            "no refresh token → unrefreshable"
        );
        assert!(block_needs_refresh(&j, "api-key-block").is_none());
        assert!(block_needs_refresh(&j, "absent").is_none());
    }

    fn seed(path: &Path, root: &Value) {
        let guard = ocean_providers::lock_auth_file(path).unwrap();
        guard.publish(&serde_json::to_vec(root).unwrap()).unwrap();
    }

    fn read(path: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn response(root: &Value, block: &'static str) -> Refreshed {
        Refreshed {
            block: block.to_string(),
            expected_block: root[block].clone(),
            used_refresh: root[block]["refresh"].as_str().unwrap().trim().to_string(),
            access: "synthetic-refreshed-access".into(),
            refresh: Some("synthetic-rotated-refresh".into()),
            id_token: None,
            scope: None,
            expires_ms: Some((unix_secs() + 3600) * 1_000),
        }
    }

    #[test]
    fn merge_never_resurrects_removed_blocks_or_clobbers_newer_login() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let original = json!({
            "claude-code": {"type":"oauth","access":"old","refresh":"old-a","expires":1},
            "openai-codex": {"type":"oauth","access":"old","refresh":"old-b","expires":1},
            "anthropic-oauth": {"type":"oauth","access":"old","refresh":"old-c","expires":1,"accountId":"fixture-account"},
            "deepseek": {"api_key":"fixture-key"}
        });
        seed(&path, &original);
        let replies = [
            response(&original, "claude-code"),
            response(&original, "openai-codex"),
            response(&original, "anthropic-oauth"),
        ];
        // A cooperating logout/login/key writer commits while refresh is away.
        let mut current = original.clone();
        current.as_object_mut().unwrap().remove("claude-code");
        current["openai-codex"] =
            json!({"type":"oauth","access":"new-login","refresh":"new-login-refresh","expires":9});
        current["deepseek"] = json!({"api_key":"updated-fixture-key"});
        seed(&path, &current);
        let applied = merge_refreshed(&path, &replies).unwrap();
        assert_eq!(applied, ["anthropic-oauth"]);
        let after = read(&path);
        assert!(after.get("claude-code").is_none());
        assert!(after["openai-codex"] == current["openai-codex"]);
        assert!(after["deepseek"] == current["deepseek"]);
        assert!(after["anthropic-oauth"]["access"] == "synthetic-refreshed-access");
        assert!(after["anthropic-oauth"]["accountId"] == original["anthropic-oauth"]["accountId"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777 == 0o600);
        }
        // Removing the whole file is not permission to recreate stale tokens.
        let guard = ocean_providers::lock_auth_file(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        drop(guard);
        assert!(merge_refreshed(&path, &replies).unwrap().is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn merge_same_refresh_newer_block_and_api_key_replacement_remain_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let original = json!({"openai-codex": {
            "type":"oauth","access":"old","refresh":"same-refresh","expires":1,"accountId":"old-account"
        }});
        let reply = response(&original, "openai-codex");
        for replacement in [
            json!({"type":"oauth","access":"new-login","refresh":"same-refresh","expires":9,"accountId":"new-account"}),
            json!({"api_key":"replacement-fixture-key"}),
        ] {
            seed(&path, &json!({"openai-codex": replacement}));
            let before = std::fs::read(&path).unwrap();
            assert!(merge_refreshed(&path, std::slice::from_ref(&reply))
                .unwrap()
                .is_empty());
            assert!(std::fs::read(&path).unwrap() == before);
        }
    }

    #[test]
    fn merge_refresh_racing_unrelated_writer_uses_its_latest_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let original = json!({
            "claude-code": {"type":"oauth","access":"old","refresh":"fixture-refresh","expires":1},
            "deepseek": {"api_key":"before"}
        });
        seed(&path, &original);
        let reply = response(&original, "claude-code");
        let worker_path = path.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::channel();
        let refresh = std::thread::spawn(move || {
            // The request already used the old credential snapshot.
            ready_tx.send(()).unwrap();
            finish_rx.recv().unwrap();
            merge_refreshed(&worker_path, &[reply]).unwrap()
        });
        ready_rx.recv().unwrap();
        let mut current = original;
        current["deepseek"] = json!({"api_key":"after"});
        seed(&path, &current);
        finish_tx.send(()).unwrap();
        assert_eq!(refresh.join().unwrap(), ["claude-code"]);
        let after = read(&path);
        assert!(after["deepseek"] == current["deepseek"]);
        assert!(after["claude-code"]["refresh"] == "synthetic-rotated-refresh");
    }

    #[test]
    fn chatgpt_refresh_rotates_tokens_without_losing_registration_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let original = json!({
            "openai-chatgpt": {
                "type":"oauth", "access":"old", "refresh":"old-refresh", "expires":1,
                "client_id":"issued-client", "ext_agent_host_id":"urn:uuid:host",
                "subject":"verified-subject", "id_token":"old-id",
                "scopes":["chatgpt.tokens.use.direct"]
            }
        });
        seed(&path, &original);
        let mut refreshed = response(&original, "openai-chatgpt");
        refreshed.id_token = Some("new-id".into());
        refreshed.scope = Some("openid profile chatgpt.tokens.use.direct".into());

        assert_eq!(
            merge_refreshed(&path, &[refreshed]).unwrap(),
            ["openai-chatgpt"]
        );
        let after = read(&path)["openai-chatgpt"].clone();
        assert_eq!(after["client_id"], "issued-client");
        assert_eq!(after["ext_agent_host_id"], "urn:uuid:host");
        assert_eq!(after["subject"], "verified-subject");
        assert_eq!(after["id_token"], "new-id");
        assert_eq!(
            after["scopes"],
            json!(["openid", "profile", "chatgpt.tokens.use.direct"])
        );
    }

    #[test]
    fn provider_catalog_refresh_only_selects_the_requested_oauth_block() {
        let blocks: Vec<_> = refreshable_blocks(Some("openai-chatgpt"))
            .into_iter()
            .map(|definition| definition.block)
            .collect();
        assert_eq!(blocks, ["openai-chatgpt"]);
    }

    #[test]
    fn merge_invalid_latest_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let original = json!({"claude-code": {"type":"oauth","access":"old","refresh":"fixture-refresh","expires":1}});
        let reply = response(&original, "claude-code");
        for invalid in [b"{invalid fixture".as_slice(), b"[]".as_slice()] {
            std::fs::write(&path, invalid).unwrap();
            let error = merge_refreshed(&path, std::slice::from_ref(&reply)).unwrap_err();
            assert!(matches!(error, MergeFailure::InvalidJson));
            assert!(std::fs::read(&path).unwrap() == invalid);
        }
    }

    #[test]
    fn refresh_error_projection_has_only_fixed_class_and_status() {
        let error = ocean_protocol::Error::ProviderError {
            status: 401,
            body: "synthetic response content that must stay unlogged".into(),
        };
        assert_eq!(refresh_error_class(&error), ("provider_status", Some(401)));
        let error = ocean_protocol::Error::Other("synthetic arbitrary detail".into());
        assert_eq!(refresh_error_class(&error), ("other", None));
    }

    #[tokio::test]
    async fn native_claude_failed_refresh_preserves_login_and_cools_down() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".credentials.json");
        let original = r#"{"claudeAiOauth":{"accessToken":"expired","refreshToken":"revoked","expiresAt":1,"scopes":["user:inference"]}}"#;
        std::fs::write(&path, original).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut env = ocean_providers::ProviderEnv::default();
        env.vars
            .insert("CLAUDE_CONFIG_DIR".into(), dir.path().display().to_string());
        env.vars.insert(
            "OCEAN_OAUTH_ANTHROPIC_TOKEN_URL".into(),
            format!("http://{}/token", listener.local_addr().unwrap()),
        );
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            let _ = socket.read(&mut buffer).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\r\n")
                .await
                .unwrap();
            listener
        });
        ensure_native_claude_fresh(env.clone()).await;
        let listener = server.await.unwrap();
        ensure_native_claude_fresh(env).await;
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), listener.accept())
                .await
                .is_err(),
            "cooldown must prevent a second grant"
        );
    }

    /// End-to-end against a fake token endpoint: the expiring block is
    /// refreshed on disk (new access + rotated refresh + future expiry), the
    /// fresh block and unrelated keys are untouched.
    #[tokio::test]
    async fn ensure_fresh_rewrites_expiring_block_via_endpoint_override() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let _ = sock.read(&mut buf).await;
                    let body =
                        r#"{"access_token":"minty","refresh_token":"rotated","expires_in":3600}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            json!({
                "claude-code": { "type": "oauth", "access": "stale", "refresh": "old-rt", "expires": 1 },
                "claude-code#2": { "type": "oauth", "access": "stale-2", "refresh": "old-rt-2", "expires": 1 },
                "deepseek": { "api_key": "keep-me" }
            })
            .to_string(),
        )
        .unwrap();

        let env = env_of(&path);
        let health = HealthStore::for_env(&env);
        let login = |token: &str| {
            let token = ocean_providers::SecretString::new(token).unwrap();
            ocean_providers::LoginKey::new(&ocean_providers::ProviderId::ClaudeCode, &token)
        };
        let weekly = ocean_providers::RefusalObservation {
            reason: ocean_providers::UnreadyReason::QuotaExhausted,
            ready_again_at: Some(unix_secs() + 500_000),
        };
        health
            .refused(&login("stale"), None, weekly, unix_secs())
            .unwrap();

        // This is the only refresh test setting the endpoint override. Restore
        // the inherited value even if an assertion or refresh task panics.
        struct RestoreEndpoint(Option<std::ffi::OsString>);
        impl Drop for RestoreEndpoint {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("OCEAN_OAUTH_ANTHROPIC_TOKEN_URL", value),
                    None => std::env::remove_var("OCEAN_OAUTH_ANTHROPIC_TOKEN_URL"),
                }
            }
        }
        let _restore = RestoreEndpoint(std::env::var_os("OCEAN_OAUTH_ANTHROPIC_TOKEN_URL"));
        std::env::set_var(
            "OCEAN_OAUTH_ANTHROPIC_TOKEN_URL",
            format!("http://{addr}/oauth/token"),
        );
        // Retry while a parallel refresh test holds the single-flight lock.
        for _ in 0..500 {
            ensure_fresh(&env).await;
            let now: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            if now["claude-code"]["access"] == "minty" && now["claude-code#2"]["access"] == "minty"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let round: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(round["claude-code"]["access"] == "minty");
        assert!(round["claude-code"]["refresh"] == "rotated");
        let exp = round["claude-code"]["expires"].as_i64().unwrap();
        assert!(exp > unix_secs() * 1_000, "expiry moved into the future");
        // A backup login is kept fresh the same way, so it is usable when the
        // main one runs out.
        assert!(round["claude-code#2"]["access"] == "minty");
        assert!(round["deepseek"]["api_key"] == "keep-me");
        let table = health.table();
        assert!(table.login_refusal(&login("minty")).is_some());
        assert!(table.login_refusal(&login("stale")).is_none());
    }

    #[tokio::test]
    async fn provider_catalog_refreshes_expired_chatgpt_token_before_model_discovery() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let _ = socket.read(&mut request).await;
            let body = r#"{"access_token":"fresh-access","refresh_token":"rotated-refresh","expires_in":3600,"id_token":"fresh-id","scope":"openid chatgpt.tokens.use.direct"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(), body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let original = json!({
            "openai-chatgpt": {
                "type":"oauth", "access":"stale-access", "refresh":"old-refresh",
                "expires":1, "client_id":"issued-client", "ext_agent_host_id":"urn:uuid:host",
                "subject":"verified-subject", "id_token":"old-id",
                "scopes":["chatgpt.tokens.use.direct"]
            },
            "deepseek":{"api_key":"keep-me"}
        });
        seed(&path, &original);

        struct RestoreEndpoint(Option<std::ffi::OsString>);
        impl Drop for RestoreEndpoint {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("OCEAN_OAUTH_CHATGPT_TOKEN_URL", value),
                    None => std::env::remove_var("OCEAN_OAUTH_CHATGPT_TOKEN_URL"),
                }
            }
        }
        let _restore = RestoreEndpoint(std::env::var_os("OCEAN_OAUTH_CHATGPT_TOKEN_URL"));
        std::env::set_var(
            "OCEAN_OAUTH_CHATGPT_TOKEN_URL",
            format!("http://{addr}/oauth/token"),
        );
        // A parallel refresh test can hold the single-flight lock, which makes
        // this pass skip; retry until the stand-in endpoint has answered.
        for _ in 0..500 {
            ensure_provider_fresh(&env_of(&path), "openai-chatgpt").await;
            if server.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        server.await.unwrap();

        let refreshed = read(&path);
        assert_eq!(refreshed["openai-chatgpt"]["access"], "fresh-access");
        assert_eq!(refreshed["openai-chatgpt"]["refresh"], "rotated-refresh");
        assert_eq!(refreshed["openai-chatgpt"]["client_id"], "issued-client");
        assert_eq!(refreshed["openai-chatgpt"]["subject"], "verified-subject");
        assert_eq!(refreshed["openai-chatgpt"]["id_token"], "fresh-id");
        assert_eq!(refreshed["deepseek"]["api_key"], "keep-me");
    }

    #[test]
    fn block_and_backups_handles_primary_backups_and_missing_blocks() {
        let primary_only = json!({
            "openai-chatgpt": { "access": "a" },
            "anthropic": { "access": "b" },
            "anthropic#backup": { "access": "c" }
        });
        assert_eq!(
            block_and_backups(&primary_only, "openai-chatgpt"),
            vec!["openai-chatgpt".to_string()]
        );

        let with_backups = json!({
            "openai-chatgpt": { "access": "a" },
            "openai-chatgpt#2": { "access": "b" },
            "openai-chatgpt#work": { "access": "c" },
            "openai-chatgpt#": { "access": "empty-label" },
            "openai-chatgpt#   ": { "access": "blank-label" },
            "openai-chatgpt-extra#2": { "access": "other-block" }
        });
        let keys = block_and_backups(&with_backups, "openai-chatgpt");
        assert_eq!(keys.first().map(String::as_str), Some("openai-chatgpt"));
        assert_eq!(keys.len(), 3);
        assert!(keys.contains(&"openai-chatgpt#2".to_string()));
        assert!(keys.contains(&"openai-chatgpt#work".to_string()));

        let missing_primary = json!({
            "deepseek": { "api_key": "k" }
        });
        assert_eq!(
            block_and_backups(&missing_primary, "openai-chatgpt"),
            vec!["openai-chatgpt".to_string()]
        );

        let backup_without_primary = json!({
            "openai-chatgpt#fallback": { "access": "d" }
        });
        assert_eq!(
            block_and_backups(&backup_without_primary, "openai-chatgpt"),
            vec![
                "openai-chatgpt".to_string(),
                "openai-chatgpt#fallback".to_string()
            ]
        );

        assert_eq!(
            block_and_backups(&Value::Null, "openai-chatgpt"),
            vec!["openai-chatgpt".to_string()]
        );
    }
}
