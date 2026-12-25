//! Keep Ocean's own logins and the borrowed Claude CLI file login fresh.
//!
//! A login is renewed for two reasons: it ends soon, or a provider refused its
//! token. Ocean renews the blocks of **its own** `auth.json` (never
//! `~/.codex/auth.json`) and the file login of the Claude CLI: it exchanges the
//! refresh token at the issuer's public-client token endpoint and replaces the
//! file as a whole (temp file + rename in the same directory).
//!
//! One login has one renewal at a time. Whoever needs that login waits for it;
//! nobody waits for the login of another provider. A renewal is a task of its own,
//! because dropping one after the issuer has answered would lose the only valid
//! refresh token.
//!
//! A failed renewal logs, rests for a minute and leaves the file as it was. A
//! response is merged only into the unchanged block that it renews, after a fresh
//! read under shared custody. No response body is logged.

use std::collections::HashMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use std::{
    io,
    path::{Path, PathBuf},
};

use futures::future::{join_all, BoxFuture, FutureExt, Shared};
use ocean_protocol::oauth::RefreshedToken;
use ocean_providers::{HealthStore, NativeClaudeRefresh, ProviderEnv, ProviderId};
use serde_json::Value;

/// Renew a token that ends within this margin, so that it outlasts a round.
const EXPIRY_MARGIN_SECS: i64 = 300;
/// After a failed renewal, leave that login alone for this long.
const FAILURE_COOLDOWN: Duration = Duration::from_secs(60);
const REFRESH_CALL_DEADLINE: Duration = Duration::from_secs(20);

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

impl RefreshableBlock {
    fn endpoint<'a>(&self, env: &'a ProviderEnv) -> &'a str {
        env.get(self.endpoint_env).unwrap_or(self.default_endpoint)
    }

    fn client_id<'a>(&self, env: &'a ProviderEnv) -> &'a str {
        env.get(self.client_id_env)
            .unwrap_or(self.default_client_id)
    }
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
fn login_blocks(provider: &ProviderId) -> &'static [&'static str] {
    match provider {
        ProviderId::ClaudeCode => &["claude-code", "anthropic-oauth"],
        ProviderId::OpenAiCodex => &["openai-codex"],
        ProviderId::OpenAiChatGpt => &["openai-chatgpt"],
        _ => &[],
    }
}

/// Whether Ocean can renew logins of `provider` at all.
pub(crate) fn renews(provider: &ProviderId) -> bool {
    !login_blocks(provider).is_empty()
}

/// Why a login is renewed.
#[derive(Clone)]
enum Need {
    /// It ends within [`EXPIRY_MARGIN_SECS`].
    Expiring,
    /// A provider refused this access token.
    Refused(String),
}

/// How a renewal ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Renewed {
    /// Nothing is left to do for the login that had to be renewed.
    Done,
    /// The issuer refused, so the person has to sign in.
    Rejected,
    /// Nobody could say. A later try can work.
    PutOff,
}

impl Renewed {
    fn failed(error: &ocean_protocol::Error) -> Self {
        match error.http_status() {
            Some(408 | 429) => Self::PutOff,
            Some(400..=499) => Self::Rejected,
            _ => Self::PutOff,
        }
    }
}

/// A renewal under way, or how the last one ended, and when.
type Renewal = Shared<BoxFuture<'static, (Renewed, Instant)>>;
/// The latest renewal of each login, by its file and its name in there.
type Renewals = HashMap<(PathBuf, String), Renewal>;

fn renewals() -> MutexGuard<'static, Renewals> {
    static RENEWALS: OnceLock<Mutex<Renewals>> = OnceLock::new();
    RENEWALS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Start `work`, unless a renewal of the same login is under way or has just failed.
/// That one is returned instead.
fn start(
    login: (PathBuf, String),
    work: impl Future<Output = Renewed> + Send + 'static,
) -> Renewal {
    let mut renewals = renewals();
    if let Some(latest) = renewals.get(&login) {
        let counts = match latest.peek() {
            None => true,
            Some((ended, at)) => *ended != Renewed::Done && at.elapsed() < FAILURE_COOLDOWN,
        };
        if counts {
            return latest.clone();
        }
    }
    let renewal = AssertUnwindSafe(work)
        .catch_unwind()
        .map(|ended| (ended.unwrap_or(Renewed::PutOff), Instant::now()))
        .boxed()
        .shared();
    // The task ends the renewal also when nobody waits for it any more. Without it
    // `peek` would call the renewal unfinished for ever.
    tokio::spawn(renewal.clone());
    renewals.insert(login, renewal.clone());
    renewal
}

/// Renew the logins of `provider` that end soon, and wait until that is done, also
/// when another caller began it. Costs a look at the files when all are fresh.
/// Never fails: without a renewal the login is what it was.
pub async fn ensure_login_fresh(env: &ProviderEnv, provider: &ProviderId) {
    renew(env, provider, Need::Expiring).await;
}

/// Whether a login of `provider` has ended and could not be renewed just now, although
/// its issuer did not refuse. After [`ensure_login_fresh`] this asks nobody again.
pub(crate) async fn renewal_is_put_off(env: &ProviderEnv, provider: &ProviderId) -> bool {
    let renewed = renew(env, provider, Need::Expiring).await;
    renewed.contains(&Renewed::PutOff)
}

/// Renew the login of `provider` whose access token `token` was refused, and wait
/// until that is done. Does nothing when the files hold another token by now.
pub(crate) async fn renew_refused(env: &ProviderEnv, provider: &ProviderId, token: &str) {
    renew(env, provider, Need::Refused(token.to_owned())).await;
}

/// Begin to renew every login of Ocean's file that ends soon, for the model list and
/// the next turns. The turn that calls this waits for its own login only.
pub(crate) async fn begin_all(env: &ProviderEnv) {
    begin(env, None, &Need::Expiring).await;
}

/// At shutdown, let the renewals under way save their results, for at most `wait`.
pub async fn finish_login_renewals(wait: Duration) {
    let latest: Vec<_> = renewals().values().cloned().collect();
    if tokio::time::timeout(wait, join_all(latest)).await.is_err() {
        tracing::warn!("exiting while a login renewal still runs");
    }
}

async fn renew(env: &ProviderEnv, provider: &ProviderId, need: Need) -> Vec<Renewed> {
    let renewals = begin(env, Some(login_blocks(provider)), &need).await;
    let mut ended = join_all(renewals).await;
    if *provider == ProviderId::ClaudeCode {
        ended.extend(renew_native_claude(env, need).await);
    }
    ended.into_iter().map(|(ended, _)| ended).collect()
}

/// Begin the renewals that `need` asks for in Ocean's file: of `blocks` and their
/// backups, or of all.
async fn begin(env: &ProviderEnv, blocks: Option<&[&str]>, need: &Need) -> Vec<Renewal> {
    let (Some(path), false) = (&env.auth_file, blocks.is_some_and(<[_]>::is_empty)) else {
        return Vec::new();
    };
    due_blocks(path, need)
        .await
        .into_iter()
        .filter(|due| blocks.is_none_or(|blocks| blocks.contains(&due.def.block)))
        .map(|due| {
            let login = (path.clone(), due.key.clone());
            let work = renew_block(env.clone(), path.clone(), due.key, need.clone());
            start(login, work)
        })
        .collect()
}

/// A block of the auth file that has to be renewed. Not `Debug`: it holds secrets.
struct DueBlock {
    def: &'static RefreshableBlock,
    key: String,
    block: Value,
}

async fn due_blocks(path: &Path, need: &Need) -> Vec<DueBlock> {
    let (path, need) = (path.to_path_buf(), need.clone());
    let due = move || {
        // Without a readable file there is nothing to renew; resolving the login
        // tells what is wrong with it.
        let json: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        let keys = BLOCKS.iter().flat_map(|def| {
            let keys = block_and_backups(&json, def.block);
            keys.into_iter().map(move |key| (def, key))
        });
        let due = keys.filter_map(|(def, key)| {
            let block = json.get(&key).filter(|block| is_due(block, &need))?;
            let block = block.clone();
            Some(DueBlock { def, key, block })
        });
        Some(due.collect())
    };
    let due = tokio::task::spawn_blocking(due).await;
    due.ok().flatten().unwrap_or_default()
}

/// Whether `block` is a login with a refresh token that `need` asks to renew.
fn is_due(block: &Value, need: &Need) -> bool {
    if block["type"] != "oauth" || trimmed(block, "refresh").is_none() {
        return false;
    }
    match need {
        Need::Refused(token) => trimmed(block, "access") == Some(token),
        // No known expiry: nothing to gain by refreshing blind.
        Need::Expiring => block["expires"].as_i64().is_some_and(|expires| {
            let secs = match expires {
                1_000_000_000_000.. => expires / 1_000,
                _ => expires,
            };
            secs <= unix_secs() + EXPIRY_MARGIN_SECS
        }),
    }
}

fn trimmed<'a>(block: &'a Value, key: &str) -> Option<&'a str> {
    let value = block.get(key)?.as_str()?.trim();
    (!value.is_empty()).then_some(value)
}

/// One exchange for the block `key`, when it still has to be renewed.
async fn renew_block(env: ProviderEnv, path: PathBuf, key: String, need: Need) -> Renewed {
    let due = due_blocks(&path, &need).await;
    let Some(due) = due.into_iter().find(|due| due.key == key) else {
        return Renewed::Done;
    };
    let endpoint = due.def.endpoint(&env);
    let issued = trimmed(&due.block, "client_id");
    let client_id = issued.unwrap_or(due.def.client_id(&env));
    if client_id.is_empty() {
        return Renewed::Done;
    }
    let refresh = trimmed(&due.block, "refresh").expect("a due block has one");
    let fresh = if due.def.block == "openai-chatgpt" {
        let resource = "https://api.openai.com/v1";
        exchange(ocean_protocol::oauth::refresh_token_with_resource(
            endpoint, client_id, refresh, resource,
        ))
        .await
    } else {
        exchange(ocean_protocol::oauth::refresh_token(
            endpoint, client_id, refresh,
        ))
        .await
    };
    let fresh = match fresh {
        Ok(fresh) => fresh,
        Err(error) => {
            let (class, status) = refresh_error_class(&error);
            tracing::warn!(
                block = %key,
                class,
                status,
                "OAuth refresh failed; leaving block as-is (60s cooldown)"
            );
            return Renewed::failed(&error);
        }
    };
    let health = HealthStore::for_env(&env);
    let block = key.clone();
    // File-lock contention must not park a Tokio worker.
    let saved = tokio::task::spawn_blocking(move || {
        let applied = merge_refreshed(&path, &key, &due.block, &fresh)?;
        if let Some(old) = trimmed(&due.block, "access").filter(|_| applied) {
            keep_health(&health, old, &fresh.access_token);
        }
        Ok::<_, MergeFailure>(applied)
    });
    match saved.await {
        Ok(Ok(applied)) => {
            if applied {
                tracing::info!(%block, "persisted refreshed OAuth token");
            }
            Renewed::Done
        }
        Ok(Err(error)) => {
            tracing::warn!(
                class = error.class(),
                published = error.published(),
                "OAuth refresh persistence unconfirmed (60s cooldown)"
            );
            Renewed::PutOff
        }
        Err(_) => {
            tracing::warn!(
                class = "storage_worker",
                "OAuth refresh persistence unconfirmed (60s cooldown)"
            );
            Renewed::PutOff
        }
    }
}

async fn exchange(
    request: impl Future<Output = ocean_protocol::Result<RefreshedToken>>,
) -> ocean_protocol::Result<RefreshedToken> {
    let answer = tokio::time::timeout(REFRESH_CALL_DEADLINE, request).await;
    answer.unwrap_or_else(|_| {
        Err(ocean_protocol::Error::InvalidResponse(
            "token refresh exceeded its deadline".into(),
        ))
    })
}

/// A renewed token is still the same login, so its limits go on.
fn keep_health(health: &HealthStore, old: &str, new: &str) {
    if let Err(error) = health.renewed(old, new, unix_secs()) {
        tracing::warn!(%error, "the limits of a renewed login are not known any more");
    }
}

/// Renew the file login of the Claude CLI, when it is the one in use.
async fn renew_native_claude(env: &ProviderEnv, need: Need) -> Option<(Renewed, Instant)> {
    let login = due_native_claude(env, &need).await?;
    let path = login.path().to_path_buf();
    let work = exchange_native_claude(env.clone(), path.clone(), need);
    Some(start((path, "claudeAiOauth".into()), work).await)
}

async fn due_native_claude(env: &ProviderEnv, need: &Need) -> Option<NativeClaudeRefresh> {
    let (env, need) = (env.clone(), need.clone());
    // Reads the file and, on a Mac, the keychain.
    let login = tokio::task::spawn_blocking(move || match need {
        Need::Expiring => ocean_providers::native_claude_refresh(&env, EXPIRY_MARGIN_SECS),
        Need::Refused(token) => ocean_providers::native_claude_refresh(&env, i64::MAX)
            .filter(|login| login.access_token().map(str::trim) == Some(&token)),
    });
    login.await.ok().flatten()
}

async fn exchange_native_claude(env: ProviderEnv, path: PathBuf, need: Need) -> Renewed {
    let login = due_native_claude(&env, &need).await;
    // The link of a profile can have changed meanwhile.
    let Some(login) = login.filter(|login| login.path() == path) else {
        return Renewed::Done;
    };
    let issuer = &BLOCKS[0];
    let result = exchange(ocean_protocol::oauth::refresh_token(
        issuer.endpoint(&env),
        issuer.client_id(&env),
        login.refresh_token(),
    ))
    .await;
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
            return Renewed::failed(&error);
        }
    };
    let Some(expires_ms) = fresh
        .expires_in_secs
        .filter(|secs| *secs > 0)
        .and_then(|secs| unix_secs().checked_add(secs))
        .and_then(|secs| secs.checked_mul(1000))
    else {
        return Renewed::PutOff;
    };
    let health = HealthStore::for_env(&env);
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
        Renewed::Done
    } else {
        tracing::warn!(
            credential_source = "claude_code_cli_auth_file",
            "borrowed Claude login renewal not published (60s cooldown)"
        );
        Renewed::PutOff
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
        Error::LeavesOwnComputers { .. } | Error::Other(_) => ("other", None),
    }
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

/// Put a response into `key`, when its entire original block is still there.
/// Comparing tokens alone cannot protect a newer login that reuses a refresh token.
fn merge_refreshed(
    auth_file: &Path,
    key: &str,
    original: &Value,
    fresh: &RefreshedToken,
) -> Result<bool, MergeFailure> {
    let guard = ocean_providers::lock_auth_file(auth_file)
        .map_err(|error| MergeFailure::Custody(error.kind()))?;
    let raw = match guard.read() {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(MergeFailure::Read(error.kind())),
    };
    let mut root: Value = serde_json::from_slice(&raw).map_err(|_| MergeFailure::InvalidJson)?;
    let map = root.as_object_mut().ok_or(MergeFailure::InvalidJson)?;
    let current = map.get_mut(key).filter(|current| *current == original);
    let Some(entry) = current.and_then(Value::as_object_mut) else {
        return Ok(false);
    };
    entry.insert("access".into(), fresh.access_token.as_str().into());
    if let Some(refresh) = &fresh.refresh_token {
        entry.insert("refresh".into(), refresh.as_str().into());
    }
    if let Some(id_token) = &fresh.id_token {
        entry.insert("id_token".into(), id_token.as_str().into());
    }
    if key.split('#').next() == Some("openai-chatgpt") {
        if let Some(scope) = &fresh.scope {
            let scopes: Vec<_> = scope.split_whitespace().collect();
            entry.insert("scopes".into(), scopes.into());
        }
    }
    if let Some(secs) = fresh.expires_in_secs {
        let expires = unix_secs().saturating_add(secs).saturating_mul(1_000);
        entry.insert("expires".into(), expires.into());
    }
    let bytes = serde_json::to_vec_pretty(&root).map_err(|_| MergeFailure::Serialization)?;
    guard.publish(&bytes).map_err(MergeFailure::Publication)?;
    Ok(true)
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

    #[test]
    fn only_a_login_with_a_refresh_token_is_renewed() {
        let soon = (unix_secs() + 60) * 1_000;
        let far = (unix_secs() + 86_400) * 1_000;
        let login =
            |expires: i64| json!({"type":"oauth","access":" a ","refresh":"r","expires":expires});
        let refused = |token: &str| Need::Refused(token.into());
        assert!(is_due(&login(soon), &Need::Expiring));
        assert!(!is_due(&login(far), &Need::Expiring));
        // A provider can refuse a token long before it ends.
        assert!(is_due(&login(far), &refused("a")));
        assert!(!is_due(&login(far), &refused("another")));
        let no_expiry = json!({"type":"oauth","access":"a","refresh":"r"});
        assert!(!is_due(&no_expiry, &Need::Expiring));
        for block in [
            json!({"type":"oauth","access":"a","expires":1}),
            json!({"api_key":"a"}),
            json!(null),
        ] {
            assert!(!is_due(&block, &Need::Expiring), "{block}");
            assert!(!is_due(&block, &refused("a")), "{block}");
        }
    }

    fn seed(path: &Path, root: &Value) {
        let guard = ocean_providers::lock_auth_file(path).unwrap();
        guard.publish(&serde_json::to_vec(root).unwrap()).unwrap();
    }

    fn read(path: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn response() -> RefreshedToken {
        RefreshedToken {
            access_token: "synthetic-refreshed-access".into(),
            refresh_token: Some("synthetic-rotated-refresh".into()),
            expires_in_secs: Some(3600),
            id_token: None,
            scope: None,
        }
    }

    /// Merge a response for `block` as it was in `original`.
    fn merge(path: &Path, original: &Value, block: &str) -> Result<bool, MergeFailure> {
        merge_refreshed(path, block, &original[block], &response())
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
        // A cooperating logout/login/key writer commits while refresh is away.
        let mut current = original.clone();
        current.as_object_mut().unwrap().remove("claude-code");
        current["openai-codex"] =
            json!({"type":"oauth","access":"new-login","refresh":"new-login-refresh","expires":9});
        current["deepseek"] = json!({"api_key":"updated-fixture-key"});
        seed(&path, &current);
        assert!(!merge(&path, &original, "claude-code").unwrap());
        assert!(!merge(&path, &original, "openai-codex").unwrap());
        assert!(merge(&path, &original, "anthropic-oauth").unwrap());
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
        assert!(!merge(&path, &original, "anthropic-oauth").unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn merge_same_refresh_newer_block_and_api_key_replacement_remain_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let original = json!({"openai-codex": {
            "type":"oauth","access":"old","refresh":"same-refresh","expires":1,"accountId":"old-account"
        }});
        for replacement in [
            json!({"type":"oauth","access":"new-login","refresh":"same-refresh","expires":9,"accountId":"new-account"}),
            json!({"api_key":"replacement-fixture-key"}),
        ] {
            seed(&path, &json!({"openai-codex": replacement}));
            let before = std::fs::read(&path).unwrap();
            assert!(!merge(&path, &original, "openai-codex").unwrap());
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
        let (worker_path, requested) = (path.clone(), original.clone());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::channel();
        let refresh = std::thread::spawn(move || {
            // The request already used the old credential snapshot.
            ready_tx.send(()).unwrap();
            finish_rx.recv().unwrap();
            merge(&worker_path, &requested, "claude-code").unwrap()
        });
        ready_rx.recv().unwrap();
        let mut current = original;
        current["deepseek"] = json!({"api_key":"after"});
        seed(&path, &current);
        finish_tx.send(()).unwrap();
        assert!(refresh.join().unwrap());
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
        let refreshed = RefreshedToken {
            id_token: Some("new-id".into()),
            scope: Some("openid profile chatgpt.tokens.use.direct".into()),
            ..response()
        };
        let block = &original["openai-chatgpt"];
        assert!(merge_refreshed(&path, "openai-chatgpt", block, &refreshed).unwrap());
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
    fn merge_invalid_latest_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let original = json!({"claude-code": {"type":"oauth","access":"old","refresh":"fixture-refresh","expires":1}});
        for invalid in [b"{invalid fixture".as_slice(), b"[]".as_slice()] {
            std::fs::write(&path, invalid).unwrap();
            let error = merge(&path, &original, "claude-code").unwrap_err();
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
        ensure_login_fresh(&env, &ProviderId::ClaudeCode).await;
        let listener = server.await.unwrap();
        ensure_login_fresh(&env, &ProviderId::ClaudeCode).await;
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
    async fn an_expiring_login_and_its_backup_are_rewritten_from_the_issuer() {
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

        let mut env = env_of(&path);
        env.vars.insert(
            "OCEAN_OAUTH_ANTHROPIC_TOKEN_URL".into(),
            format!("http://{addr}/oauth/token"),
        );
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

        ensure_login_fresh(&env, &ProviderId::ClaudeCode).await;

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

        let mut env = env_of(&path);
        env.vars.insert(
            "OCEAN_OAUTH_CHATGPT_TOKEN_URL".into(),
            format!("http://{addr}/oauth/token"),
        );
        ensure_login_fresh(&env, &ProviderId::OpenAiChatGpt).await;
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
