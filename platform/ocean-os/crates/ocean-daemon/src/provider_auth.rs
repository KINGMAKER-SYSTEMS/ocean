//! Coding-plan logins over HTTP — web identity program M3.
//!
//! See `docs/specs/2026-09-25-ocean-web-identity-and-node-linking-program.md`.
//! The TUI's `/login` was the only way to sign this node into a Claude or
//! Codex subscription; these routes let any operator-authenticated surface do
//! the same, so a coworker can manage their node's plans from the web.
//!
//! | Route | Answers |
//! |---|---|
//! | `GET /v1/auth/providers` | status of every OAuth provider, never a token |
//! | `POST /v1/auth/providers/{provider}/login` | starts a login: `attempt_id`, `authorize_url` |
//! | `GET /v1/auth/providers/{provider}/login/{attempt_id}` | `pending` / `succeeded` / `failed` / `cancelled` |
//! | `DELETE /v1/auth/providers/{provider}/login/{attempt_id}` | cancels a pending attempt |
//! | `POST /v1/auth/providers/{provider}/logout` | clears credentials and reports remote revocation status |
//!
//! `?account=<label>` on login and logout names a backup login of the provider.
//!
//! Every route is operator-authenticated through the same fail-closed
//! principal as room authority mutations ([`crate::room_operator`]): a Cookie
//! header or foreign Origin is refused on shape, a missing key file is 503.
//! Status is gated too — whether a node holds a subscription is the owner's
//! business.
//!
//! The browser flow itself is unchanged from the TUI: `ocean-oauth` binds the
//! provider's localhost callback on THIS machine, so one-click completion
//! works when the browser that opens `authorize_url` runs on the same machine
//! as the daemon. A browser elsewhere reaches GitHub-style consent but its
//! redirect to `localhost` lands on the wrong computer; the attempt then times
//! out (300s) as `failed`. The remote code-paste fallback is an open question
//! in the program spec, not something this module pretends to do.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use ocean_oauth::{OAuthProvider, PublicationFence};
use ocean_providers::{
    CredentialOrigin, HealthStore, HealthTable, LoginKey, ProviderEnv, ProviderId, UnreadyReason,
};
use serde_json::{json, Value};

use crate::room_agent_authority::ApiError;
use crate::room_operator::OperatorIdentity;
use crate::AppState;

type RouteResult = Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)>;

#[derive(Debug, Clone, PartialEq, Eq)]
enum AttemptState {
    Pending,
    Succeeded,
    Failed(String),
    Cancelled,
}

impl AttemptState {
    fn wire(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Succeeded => "succeeded",
            Self::Failed(_) => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// What a login task reports when it ends. `Ok` means tokens were written.
type LoginTask = tokio::task::JoinHandle<Result<(), &'static str>>;

struct Attempt {
    id: String,
    state: AttemptState,
    task: Option<LoginTask>,
    publication: PublicationFence,
}

/// The daemon's in-memory record of provider login attempts: at most one per
/// provider, the latest. Restarting the daemon forgets them, which is correct:
/// the callback server they were waiting on died with it.
#[derive(Default)]
pub(crate) struct ProviderLogins {
    /// `None` resolves the auth file per request exactly as `ocean-oauth` does
    /// (`OCEAN_AUTH_FILE`, then the default config path). Tests pin a temp file.
    auth_file: Option<PathBuf>,
    attempts: Mutex<HashMap<&'static str, Attempt>>,
    operations: [Arc<tokio::sync::Mutex<()>>; 3],
    #[cfg(test)]
    provider_env: ProviderEnv,
}

impl ProviderLogins {
    #[cfg(test)]
    pub(crate) fn with_auth_file(auth_file: PathBuf) -> Self {
        Self::with_provider_env(ProviderEnv {
            auth_file: Some(auth_file),
            ..ProviderEnv::default()
        })
    }

    #[cfg(test)]
    pub(crate) fn with_provider_env(provider_env: ProviderEnv) -> Self {
        Self {
            auth_file: provider_env.auth_file.clone(),
            provider_env,
            ..Self::default()
        }
    }

    /// Finds the programs of plans in `folder` and nowhere else.
    #[cfg(test)]
    pub(crate) fn with_programs_in(folder: &std::path::Path) -> Self {
        let mut logins = Self::default();
        let path = folder.to_string_lossy().into_owned();
        logins.provider_env.vars.insert("PATH".into(), path);
        logins
    }

    fn operation(&self, provider: OAuthProvider) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            &self.operations[match provider {
                OAuthProvider::Claude => 0,
                OAuthProvider::Codex => 1,
                OAuthProvider::ChatGptPlan => 2,
            }],
        )
    }

    pub(crate) fn provider_env(&self) -> ProviderEnv {
        #[cfg(test)]
        {
            self.provider_env.clone()
        }
        #[cfg(not(test))]
        {
            ProviderEnv::from_process()
        }
    }

    pub(crate) fn models_provider_env(&self) -> ProviderEnv {
        #[cfg(test)]
        if self.auth_file.is_some() {
            return self.provider_env.clone();
        }
        ProviderEnv::from_process()
    }

    fn attempts(&self) -> std::sync::MutexGuard<'_, HashMap<&'static str, Attempt>> {
        // A poisoned map only means a panic mid-update of plain data; the
        // entries are still meaningful, so recover rather than wedge logins.
        self.attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn login_projection(&self, provider: OAuthProvider) -> Value {
        match self.attempts().get(provider.label()) {
            Some(attempt) => attempt_json(provider, attempt),
            None => Value::Null,
        }
    }
}

/// Called only while the provider operation lease is held. Retain the fence
/// in the row throughout settlement: a disconnected HTTP caller may drop this
/// future after taking the JoinHandle, but the next operation still finds and
/// settles the same revoked publication custody.
async fn cancel_and_settle(logins: &ProviderLogins, provider: OAuthProvider) {
    let (publication, task) = {
        let mut attempts = logins.attempts();
        let Some(attempt) = attempts.get_mut(provider.label()) else {
            return;
        };
        attempt.publication.cancel();
        let task = attempt.task.take();
        if let Some(task) = &task {
            task.abort();
        }
        (attempt.publication.clone(), task)
    };
    if let Some(task) = task {
        let _ = task.await;
    }
    publication.settle().await;
    if let Some(attempt) = logins.attempts().get_mut(provider.label()) {
        if attempt.state == AttemptState::Pending {
            attempt.state = if publication.published() {
                AttemptState::Succeeded
            } else {
                AttemptState::Cancelled
            };
        }
    }
}

/// A fixed failure code for the browser. The flow's own error text can carry a
/// provider's raw response body, an attacker-chosen `error_description` from
/// the localhost callback, or the auth file's absolute path. Only this fixed
/// classification may reach clients or logs.
fn failure_code(error: &anyhow::Error) -> &'static str {
    let text = format!("{error:#}");
    if text.contains("timed out") {
        "timeout"
    } else if text.contains("authorization failed") {
        "denied"
    } else if text.contains("state") && text.contains("mismatch") {
        "state_mismatch"
    } else if text.contains("token exchange failed") || text.contains("accountId") {
        "exchange_failed"
    } else if text.contains("already signed in") {
        "same_account"
    } else if text.contains("auth file") || text.contains("auth dir") {
        "write_failed"
    } else {
        "login_failed"
    }
}

fn log_login_failure(provider: OAuthProvider, error: &anyhow::Error) {
    tracing::warn!(
        provider = provider.label(),
        classification = failure_code(error),
        "provider login failed"
    );
}

fn attempt_json(provider: OAuthProvider, attempt: &Attempt) -> Value {
    let mut body = json!({
        "provider": provider.label(),
        "attempt_id": attempt.id,
        "state": attempt.state.wire(),
    });
    if let AttemptState::Failed(reason) = &attempt.state {
        body["error"] = json!(reason);
    }
    body
}

fn mint_attempt_id() -> String {
    let mut bytes = [0_u8; 16];
    // A non-random id would only let one attempt's poll read another's state;
    // it authorizes nothing, so a zeroed fallback is not a security failure.
    let _ = getrandom::fill(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn provider_from_path(raw: &str) -> Result<OAuthProvider, ApiError> {
    OAuthProvider::from_label(raw).ok_or(ApiError::not_found("unknown_provider"))
}

/// `None` is the main login.
fn check_account(account: Option<&str>) -> Result<(), ApiError> {
    match account {
        Some(label) if !ocean_oauth::valid_account_label(label) => {
            Err(ApiError::bad_request("invalid_account"))
        }
        _ => Ok(()),
    }
}

fn provider_id(provider: OAuthProvider) -> ProviderId {
    match provider {
        OAuthProvider::Claude => ProviderId::ClaudeCode,
        OAuthProvider::Codex => ProviderId::OpenAiCodex,
        OAuthProvider::ChatGptPlan => ProviderId::OpenAiChatGpt,
    }
}

fn display_label(provider: OAuthProvider) -> &'static str {
    match provider {
        OAuthProvider::Claude => "Claude (Pro/Max plan)",
        OAuthProvider::Codex => "Codex OAuth",
        OAuthProvider::ChatGptPlan => "ChatGPT plan",
    }
}

const CREDENTIALED_PROVIDERS: [ProviderId; 13] = [
    ProviderId::DeepSeek,
    ProviderId::OpenAi,
    ProviderId::OpenAiCodex,
    ProviderId::OpenAiChatGpt,
    ProviderId::Anthropic,
    ProviderId::ClaudeCode,
    ProviderId::MiniMax,
    ProviderId::Kimi,
    ProviderId::KimiCoding,
    ProviderId::Glm,
    ProviderId::Google,
    ProviderId::Xai,
    ProviderId::OpenAiCompatible,
];

fn account_statuses(env: &ProviderEnv, provider: &ProviderId, health: &HealthTable) -> Vec<Value> {
    ocean_providers::provider_accounts(env, provider)
        .into_iter()
        .map(|account| {
            let login = LoginKey::new(provider, &account.credential.secret);
            let (status, resets_in_secs) = match health.login_refusal(&login) {
                // It stays the provider's last word when the rest is over.
                Some(refusal) if refusal.reason == UnreadyReason::Unauthenticated => {
                    ("rejected", None)
                }
                Some(refusal) if !health.left(refusal).is_zero() => {
                    ("resting", Some(health.left(refusal).as_secs()))
                }
                _ => ("ready", None),
            };
            json!({
                "account": account.label,
                "status": status,
                "resets_in_secs": resets_in_secs,
            })
        })
        .collect()
}

/// Non-secret login pools keyed by the provider ids used in model routes.
pub(crate) fn provider_account_statuses(
    env: &ProviderEnv,
) -> std::collections::BTreeMap<String, Vec<Value>> {
    let health = HealthStore::for_env(env).table();
    CREDENTIALED_PROVIDERS
        .iter()
        .filter_map(|provider| {
            let accounts = account_statuses(env, provider, &health);
            (!accounts.is_empty()).then(|| (provider.as_str().to_owned(), accounts))
        })
        .collect()
}

/// A login whose plan or balance is used up, by its label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpentLogin {
    pub(crate) provider: String,
    pub(crate) account: String,
    pub(crate) since_ms: i64,
    pub(crate) until_ms: i64,
}

/// The logins that rest because their plan is used up. One that was only asked too
/// often is not among them.
pub(crate) fn spent_logins(env: &ProviderEnv) -> Vec<SpentLogin> {
    let health = HealthStore::for_env(env).table();
    let mut spent = Vec::new();
    if !health.any_rests() {
        return spent;
    }
    for provider in &CREDENTIALED_PROVIDERS {
        for account in ocean_providers::provider_accounts(env, provider) {
            let login = LoginKey::new(provider, &account.credential.secret);
            let refusal = health.login_refusal(&login).filter(|refusal| {
                let reason = refusal.reason;
                matches!(
                    reason,
                    UnreadyReason::QuotaExhausted | UnreadyReason::NoBalance
                ) && !health.left(refusal).is_zero()
            });
            spent.extend(refusal.map(|refusal| SpentLogin {
                provider: provider.as_str().into(),
                account: account.label,
                since_ms: refusal.since * 1_000,
                until_ms: refusal.ready_again_at * 1_000,
            }));
        }
    }
    spent
}

/// Stored OAuth facts and effective runtime credentials are independent. Use
/// the runtime resolver even with an expired/present/unreadable Ocean block.
fn provider_status(logins: &ProviderLogins, provider: OAuthProvider, now_ms: i64) -> Value {
    let block = ocean_oauth::oauth_block_status(provider, logins.auth_file.clone());
    let effective =
        ocean_providers::resolve_credential_origin(&logins.provider_env(), &provider_id(provider));
    let source = effective
        .as_ref()
        .ok()
        .and_then(|credential| credential.as_ref())
        .and_then(source_label);
    let status = if source.is_some() {
        "signed_in"
    } else if effective.is_err() || block.is_err() {
        "unknown"
    } else if block
        .as_ref()
        .is_ok_and(|block| block.present && block.expires_ms.is_some_and(|ms| ms <= now_ms))
    {
        "expired"
    } else {
        "signed_out"
    };
    let stored = match &block {
        Ok(block) => {
            json!({ "present": block.present, "refreshable": block.refreshable, "expires_at_ms": block.expires_ms })
        }
        Err(_) => json!({ "error": "auth_file_unreadable" }),
    };
    // Every login for this provider, in the order failover uses them, and
    // when each resting one is expected back. Labels only, never tokens.
    let provider_key = provider_id(provider);
    let env = logins.provider_env();
    let health = HealthStore::for_env(&env).table();
    let accounts = account_statuses(&env, &provider_key, &health);
    json!({
        "provider": provider.label(),
        "label": display_label(provider),
        "kind": "oauth",
        "accounts": accounts,
        "status": status,
        "source": source,
        // Expiry is known here only for the stored Ocean OAuth block.
        "expires_at_ms": if source == Some("auth_file") { block.as_ref().ok().and_then(|b| b.expires_ms) } else { None },
        "stored": stored,
        "login": logins.login_projection(provider),
    })
}

fn source_label(source: &CredentialOrigin) -> Option<&'static str> {
    match source {
        CredentialOrigin::Env => Some("env"),
        CredentialOrigin::CodexCliAuthFile => Some("codex_cli"),
        CredentialOrigin::ClaudeCodeCliAuthFile => Some("claude_cli"),
        CredentialOrigin::ClaudeCodeKeychain => Some("claude_keychain"),
        CredentialOrigin::OceanAuthFile => Some("auth_file"),
        CredentialOrigin::NotRequired => None,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

fn authorize(operator: &OperatorIdentity, headers: &HeaderMap) -> Result<(), ApiError> {
    operator
        .authorize(headers)
        .map(|_| ())
        .map_err(ApiError::from)
}

pub(crate) async fn list_inner(
    operator: &OperatorIdentity,
    logins: &Arc<ProviderLogins>,
    headers: &HeaderMap,
) -> RouteResult {
    authorize(operator, headers).map_err(ApiError::response)?;
    let logins = Arc::clone(logins);
    let providers = tokio::task::spawn_blocking(move || {
        let now = now_ms();
        OAuthProvider::ALL
            .into_iter()
            .map(|provider| provider_status(&logins, provider, now))
            .collect::<Vec<Value>>()
    })
    .await
    .map_err(|_| ApiError::internal("status_unavailable").response())?;
    Ok((
        StatusCode::OK,
        Json(json!({"ok": true, "providers": providers})),
    ))
}

pub(crate) async fn start_inner(
    operator: &OperatorIdentity,
    logins: &Arc<ProviderLogins>,
    headers: &HeaderMap,
    raw_provider: &str,
    account: Option<&str>,
) -> RouteResult {
    authorize(operator, headers).map_err(ApiError::response)?;
    let provider = provider_from_path(raw_provider).map_err(ApiError::response)?;
    check_account(account).map_err(ApiError::response)?;
    let _operation = logins.operation(provider).lock_owned().await;

    // A new login replaces a pending one: cancel it and wait for its task to
    // stop, then bind. The old listener closes a beat after its task ends
    // (Codex's port is fixed at 1455), so a superseding bind retries briefly.
    let superseding = logins
        .attempts()
        .get(provider.label())
        .is_some_and(|a| a.state == AttemptState::Pending);
    cancel_and_settle(logins, provider).await;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    let session = loop {
        match ocean_oauth::begin(provider, account, logins.auth_file.clone()).await {
            Ok(session) => break session,
            Err(_) if superseding && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Err(_) => {
                tracing::warn!(
                    provider = provider.label(),
                    classification = "login_unavailable",
                    "provider login could not start"
                );
                return Err(ApiError::conflict("login_unavailable").response());
            }
        }
    };
    let authorize_url = session.authorize_url.clone();
    let id = mint_attempt_id();

    // Spawn and register under ONE lock acquisition: no window in which the row
    // exists without its task (a concurrent cancel could not abort it) or the
    // task exists without its row (a fast finish could not record itself).
    let task_logins = Arc::clone(logins);
    let task_id = id.clone();
    let publication = PublicationFence::default();
    let task_publication = publication.clone();
    let mut attempts = logins.attempts();
    let task = tokio::spawn(async move {
        let outcome = session.finish_with_publication(task_publication).await;
        let mut attempts = task_logins.attempts();
        let result = match &outcome {
            Ok(_) => Ok(()),
            Err(error) => Err(failure_code(error)),
        };
        let Some(attempt) = attempts.get_mut(provider.label()) else {
            return result;
        };
        // A newer attempt owns the row, or a cancel already settled it.
        if attempt.id != task_id || attempt.state != AttemptState::Pending {
            return result;
        }
        attempt.task = None;
        attempt.state = match outcome {
            Ok(_) => {
                tracing::info!(provider = provider.label(), "provider login completed");
                AttemptState::Succeeded
            }
            Err(error) => {
                log_login_failure(provider, &error);
                AttemptState::Failed(failure_code(&error).to_string())
            }
        };
        result
    });
    attempts.insert(
        provider.label(),
        Attempt {
            id: id.clone(),
            state: AttemptState::Pending,
            task: Some(task),
            publication,
        },
    );
    drop(attempts);

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "ok": true,
            "provider": provider.label(),
            "attempt_id": id,
            "state": "pending",
            "authorize_url": authorize_url,
            "same_machine_required": true,
        })),
    ))
}

fn attempt_for(
    logins: &ProviderLogins,
    provider: OAuthProvider,
    attempt_id: &str,
) -> Result<Value, ApiError> {
    let attempts = logins.attempts();
    let attempt = attempts
        .get(provider.label())
        .filter(|attempt| attempt.id == attempt_id)
        .ok_or(ApiError::not_found("unknown_attempt"))?;
    Ok(attempt_json(provider, attempt))
}

pub(crate) fn poll_inner(
    operator: &OperatorIdentity,
    logins: &ProviderLogins,
    headers: &HeaderMap,
    raw_provider: &str,
    attempt_id: &str,
) -> RouteResult {
    authorize(operator, headers).map_err(ApiError::response)?;
    let provider = provider_from_path(raw_provider).map_err(ApiError::response)?;
    let mut body = attempt_for(logins, provider, attempt_id).map_err(ApiError::response)?;
    body["ok"] = json!(true);
    Ok((StatusCode::OK, Json(body)))
}

pub(crate) async fn cancel_inner(
    operator: &OperatorIdentity,
    logins: &ProviderLogins,
    headers: &HeaderMap,
    raw_provider: &str,
    attempt_id: &str,
) -> RouteResult {
    authorize(operator, headers).map_err(ApiError::response)?;
    let provider = provider_from_path(raw_provider).map_err(ApiError::response)?;
    let _operation = logins.operation(provider).lock_owned().await;
    attempt_for(logins, provider, attempt_id).map_err(ApiError::response)?;
    cancel_and_settle(logins, provider).await;
    let mut body = attempt_for(logins, provider, attempt_id).map_err(ApiError::response)?;
    body["ok"] = json!(true);
    Ok((StatusCode::OK, Json(body)))
}

pub(crate) async fn logout_inner(
    operator: &OperatorIdentity,
    logins: &ProviderLogins,
    headers: &HeaderMap,
    raw_provider: &str,
    account: Option<&str>,
) -> RouteResult {
    authorize(operator, headers).map_err(ApiError::response)?;
    let provider = provider_from_path(raw_provider).map_err(ApiError::response)?;
    check_account(account).map_err(ApiError::response)?;
    let account = account.map(str::to_owned);
    let operation = logins.operation(provider).lock_owned().await;
    // Settle a racing login FIRST, so tokens it was about to write land before
    // the removal below rather than after it.
    cancel_and_settle(logins, provider).await;
    let auth_file = logins.auth_file.clone();
    let logout = async move { ocean_oauth::logout(provider, account.as_deref(), auth_file).await };
    let outcome = spawn_logout_with_custody(operation, logout)
        .await
        .map_err(|_| logout_failed())?
        .map_err(|_| {
            tracing::warn!(
                provider = provider.label(),
                classification = "logout_failed",
                "provider logout failed"
            );
            logout_failed()
        })?;
    Ok((StatusCode::OK, Json(logout_response(provider, &outcome))))
}

fn logout_failed() -> (StatusCode, Json<Value>) {
    ApiError::internal("logout_failed")
        .saying("Ocean could not remove the login from its file.")
        .response()
}

fn spawn_logout_with_custody(
    operation: tokio::sync::OwnedMutexGuard<()>,
    logout: impl std::future::Future<Output = anyhow::Result<ocean_oauth::LogoutOutcome>>
        + Send
        + 'static,
) -> tokio::task::JoinHandle<anyhow::Result<ocean_oauth::LogoutOutcome>> {
    tokio::spawn(async move {
        // Dropping the HTTP waiter cannot detach removal/revocation from its lease.
        let _operation = operation;
        logout.await
    })
}

fn logout_response(provider: OAuthProvider, outcome: &ocean_oauth::LogoutOutcome) -> Value {
    json!({"ok": true, "provider": provider.label(), "removed": outcome.removed,
        "remote_revocation": outcome.remote_revocation, "message": outcome.message()})
}

fn flatten(result: RouteResult) -> (StatusCode, Json<Value>) {
    result.unwrap_or_else(|error| error)
}

/// `GET /v1/auth/providers`.
pub(crate) async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    flatten(list_inner(&state.room_operator, &state.provider_logins, &headers).await)
}

/// Optional query on the login and logout routes.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct AccountQuery {
    /// The label of a backup login. Without it the main login is meant.
    account: Option<String>,
}

/// `POST /v1/auth/providers/{provider}/login[?account=<label>]`.
pub(crate) async fn start(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<AccountQuery>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    flatten(
        start_inner(
            &state.room_operator,
            &state.provider_logins,
            &headers,
            &provider,
            query.account.as_deref(),
        )
        .await,
    )
}

/// `GET /v1/auth/providers/{provider}/login/{attempt_id}`.
pub(crate) async fn poll(
    State(state): State<AppState>,
    Path((provider, attempt_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    flatten(poll_inner(
        &state.room_operator,
        &state.provider_logins,
        &headers,
        &provider,
        &attempt_id,
    ))
}

/// `DELETE /v1/auth/providers/{provider}/login/{attempt_id}`.
pub(crate) async fn cancel(
    State(state): State<AppState>,
    Path((provider, attempt_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    flatten(
        cancel_inner(
            &state.room_operator,
            &state.provider_logins,
            &headers,
            &provider,
            &attempt_id,
        )
        .await,
    )
}

/// `POST /v1/auth/providers/{provider}/logout[?account=<label>]`.
pub(crate) async fn logout(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<AccountQuery>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    flatten(
        logout_inner(
            &state.room_operator,
            &state.provider_logins,
            &headers,
            &provider,
            query.account.as_deref(),
        )
        .await,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    const KEY: &str = "test-operator-key";

    fn operator() -> OperatorIdentity {
        OperatorIdentity::for_test(Some(KEY), vec!["http://127.0.0.1:8790".into()])
    }

    fn authed() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            crate::room_operator::OPERATOR_HEADER,
            HeaderValue::from_static(KEY),
        );
        headers
    }

    fn logins(body: Option<&str>) -> (tempfile::TempDir, Arc<ProviderLogins>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        if let Some(body) = body {
            std::fs::write(&path, body).unwrap();
        }
        (dir, Arc::new(ProviderLogins::with_auth_file(path)))
    }

    fn body(result: RouteResult) -> (StatusCode, Value) {
        let (status, Json(value)) = flatten(result);
        (status, value)
    }

    #[tokio::test]
    async fn dropped_logout_waiter_keeps_lease_through_async_revocation() {
        let (_dir, logins) = logins(None);
        let operation = logins
            .operation(OAuthProvider::ChatGptPlan)
            .lock_owned()
            .await;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let request = tokio::spawn(async move {
            spawn_logout_with_custody(operation, async move {
                // Synthetic revocation pending after local credential detachment.
                started_tx.send(()).unwrap();
                finish_rx.await.unwrap();
                Ok(ocean_oauth::LogoutOutcome {
                    removed: true,
                    remote_revocation: ocean_oauth::RemoteRevocation::Confirmed,
                })
            })
            .await
        });
        started_rx.await.unwrap();
        request.abort();
        let _ = request.await;
        assert!(logins
            .operation(OAuthProvider::ChatGptPlan)
            .try_lock()
            .is_err());
        assert!(logins.operation(OAuthProvider::Codex).try_lock().is_ok());
        finish_tx.send(()).unwrap();
        let _settled = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            logins.operation(OAuthProvider::ChatGptPlan).lock_owned(),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn chatgpt_logout_route_preserves_registration_and_reports_unconfirmed() {
        let (_dir, logins) = logins(Some(
            r#"{"openai-chatgpt":{"client_id":"dynamic_agent_client","refresh":"synthetic-refresh","subject":"synthetic-account","ext_agent_host_id":"urn:uuid:synthetic"},"openai-codex":{"access":"synthetic-codex"}}"#,
        ));
        let (status, response) =
            body(logout_inner(&operator(), &logins, &authed(), "chatgpt", None).await);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(response["remote_revocation"], "unconfirmed");
        assert_eq!(response["removed"], true);
        assert!(response["message"]
            .as_str()
            .unwrap()
            .contains("not confirmed"));
        let root: Value =
            serde_json::from_slice(&std::fs::read(logins.auth_file.as_ref().unwrap()).unwrap())
                .unwrap();
        assert_eq!(root["openai-chatgpt"]["subject"], "synthetic-account");
        assert!(root["openai-chatgpt"].get("refresh").is_none());
        assert_eq!(root["openai-codex"]["access"], "synthetic-codex");
    }

    #[test]
    fn chatgpt_logout_response_distinguishes_local_clear_from_remote_revocation() {
        let outcome = ocean_oauth::LogoutOutcome {
            removed: true,
            remote_revocation: ocean_oauth::RemoteRevocation::Unconfirmed,
        };
        let body = logout_response(OAuthProvider::ChatGptPlan, &outcome);
        assert_eq!(body["ok"], true);
        assert_eq!(body["removed"], true);
        assert_eq!(body["remote_revocation"], "unconfirmed");
        assert!(body["message"]
            .as_str()
            .unwrap()
            .contains("ChatGPT Settings"));
    }

    #[tokio::test]
    async fn every_route_fails_closed_without_the_operator_key() {
        let (_dir, logins) = logins(None);
        let operator = operator();

        let (status, value) = body(list_inner(&operator, &logins, &HeaderMap::new()).await);
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(value["error"], "operator_credential_missing");

        let mut wrong = HeaderMap::new();
        wrong.insert(
            crate::room_operator::OPERATOR_HEADER,
            HeaderValue::from_static("nope"),
        );
        let (status, _) = body(logout_inner(&operator, &logins, &wrong, "claude", None).await);
        assert_eq!(status, StatusCode::FORBIDDEN);

        // A browser's ambient cookie is refused on shape, even with the key.
        let mut cookie = authed();
        cookie.insert(axum::http::header::COOKIE, HeaderValue::from_static("a=b"));
        let (status, value) = body(list_inner(&operator, &logins, &cookie).await);
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(value["error"], "ambient_credential_rejected");

        let unconfigured = OperatorIdentity::for_test(None, Vec::new());
        let (status, _) = body(list_inner(&unconfigured, &logins, &authed()).await);
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn status_reports_blocks_without_tokens() {
        let far_future = now_ms() + 3_600_000;
        let (_dir, logins) = logins(Some(&format!(
            r#"{{"claude-code":{{"type":"oauth","access":"secret-access","refresh":"secret-refresh","expires":{far_future}}},
                "openai-codex":{{"type":"oauth","access":"old","expires":1000}}}}"#
        )));
        let (status, value) = body(list_inner(&operator(), &logins, &authed()).await);
        assert_eq!(status, StatusCode::OK);
        let text = value.to_string();
        assert!(!text.contains("secret-access") && !text.contains("secret-refresh"));
        let providers = value["providers"].as_array().unwrap();
        assert_eq!(providers[0]["provider"], "claude");
        assert_eq!(providers[0]["status"], "signed_in");
        assert_eq!(providers[0]["source"], "auth_file");
        assert_eq!(providers[0]["expires_at_ms"], far_future);
        // Expired with no refresh token: the plan needs a new browser login.
        assert_eq!(providers[1]["provider"], "codex");
        assert_eq!(providers[1]["status"], "expired");
    }

    #[test]
    fn account_statuses_keep_the_failover_order_and_show_what_rests() {
        use ocean_providers::{RefusalObservation, SecretString};

        let (dir, logins) = logins(Some(
            r#"{"openai-codex":{"type":"oauth","access":"main-secret","accountId":"acct-main"},
                "openai-codex#2":{"type":"oauth","access":"backup-secret","accountId":"acct-two"},
                "openai-codex#3":{"type":"oauth","access":"dead-secret"},
                "openai-codex#4":{"type":"oauth","access":"busy-secret"}}"#,
        ));
        let mut env = logins.provider_env();
        let config_dir = dir.path().display().to_string();
        env.vars.insert("OCEAN_CONFIG_DIR".into(), config_dir);
        let now = now_ms() / 1_000;
        for (token, reason, rest, seen_at) in [
            ("main-secret", UnreadyReason::QuotaExhausted, 42, now),
            // Its rest is long over, but nothing says that the login works again.
            (
                "dead-secret",
                UnreadyReason::Unauthenticated,
                60,
                now - 9_000,
            ),
            ("busy-secret", UnreadyReason::RateLimited, 90, now),
        ] {
            let login = LoginKey::new(&ProviderId::OpenAiCodex, &SecretString::new(token).unwrap());
            let seen = RefusalObservation {
                reason,
                ready_again_at: Some(seen_at + rest),
            };
            HealthStore::for_env(&env)
                .refused(&login, None, seen, seen_at)
                .unwrap();
        }

        let mut statuses = provider_account_statuses(&env);
        let accounts = statuses.get_mut("openai-codex").unwrap();
        accounts[3]["resets_in_secs"].take();
        let resets_in = accounts[0]["resets_in_secs"].take();
        assert!((30..=42).contains(&resets_in.as_u64().unwrap()));
        assert_eq!(
            json!(statuses["openai-codex"]),
            json!([
                {"account":"main", "status":"resting", "resets_in_secs":null},
                {"account":"2", "status":"ready", "resets_in_secs":null},
                {"account":"3", "status":"rejected", "resets_in_secs":null},
                {"account":"4", "status":"resting", "resets_in_secs":null}
            ])
        );
        let spent = SpentLogin {
            provider: "openai-codex".into(),
            account: "main".into(),
            since_ms: now * 1_000,
            until_ms: (now + 42) * 1_000,
        };
        assert_eq!(spent_logins(&env), [spent], "one is used up, one only busy");
        let serialized = serde_json::to_string(&statuses).unwrap();
        for secret in ["main-secret", "backup-secret", "acct-main", "acct-two"] {
            assert!(!serialized.contains(secret));
        }
    }

    #[tokio::test]
    async fn signed_out_when_the_file_is_absent_and_logout_is_idempotent() {
        let (_dir, logins) = logins(Some(r#"{"claude-code":{"type":"oauth","access":"a"}}"#));
        let (_, value) = body(logout_inner(&operator(), &logins, &authed(), "claude", None).await);
        assert_eq!(value["removed"], true);
        let (_, value) = body(logout_inner(&operator(), &logins, &authed(), "claude", None).await);
        assert_eq!(value["removed"], false);
        let (_, value) = body(list_inner(&operator(), &logins, &authed()).await);
        assert_eq!(value["providers"][0]["status"], "signed_out");
        assert_eq!(value["providers"][0]["login"], Value::Null);
    }

    #[tokio::test]
    async fn a_login_that_cannot_be_removed_is_said_in_words() {
        let (_dir, logins) = logins(Some("no JSON"));
        let (status, value) =
            body(logout_inner(&operator(), &logins, &authed(), "claude", None).await);
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(value["error"], "logout_failed");
        assert_eq!(
            value["message"],
            "Ocean could not remove the login from its file."
        );
    }

    #[tokio::test]
    async fn unknown_providers_and_attempts_are_404() {
        let (_dir, logins) = logins(None);
        let (status, value) =
            body(logout_inner(&operator(), &logins, &authed(), "gemini", None).await);
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value["error"], "unknown_provider");
        let (status, value) = body(poll_inner(
            &operator(),
            &logins,
            &authed(),
            "claude",
            "no-such-attempt",
        ));
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value["error"], "unknown_attempt");
    }

    #[tokio::test]
    async fn a_foreign_origin_is_refused_even_with_the_key() {
        let (_dir, logins) = logins(None);
        let mut headers = authed();
        headers.insert(
            axum::http::header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        let (status, value) =
            body(start_inner(&operator(), &logins, &headers, "claude", None).await);
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(value["error"], "foreign_origin_rejected");
        assert!(logins.attempts().is_empty(), "no login started");
    }

    #[test]
    fn failures_reach_clients_as_fixed_codes_only() {
        let cases = [
            (
                anyhow::anyhow!("login timed out waiting for browser callback after 300s"),
                "timeout",
            ),
            (
                anyhow::anyhow!("authorization failed: <script>attacker text</script>"),
                "denied",
            ),
            (
                anyhow::anyhow!("anthropic token exchange failed: 400 {{\"raw\":\"body\"}}"),
                "exchange_failed",
            ),
            (
                anyhow::anyhow!("boom").context("failed to finalize auth file /Users/x/auth.json"),
                "write_failed",
            ),
            (
                anyhow::anyhow!("this account is already signed in as `main`"),
                "same_account",
            ),
            (anyhow::anyhow!("something else"), "login_failed"),
        ];
        for (error, code) in cases {
            assert_eq!(failure_code(&error), code, "{error:#}");
        }
    }

    #[tokio::test]
    async fn logout_settles_a_pending_login_before_removing_the_block() {
        let (_dir, logins) = logins(Some(r#"{"claude-code":{"type":"oauth","access":"a"}}"#));
        let (_, started) = body(start_inner(&operator(), &logins, &authed(), "claude", None).await);
        let attempt = started["attempt_id"].as_str().unwrap().to_string();
        let (_, out) = body(logout_inner(&operator(), &logins, &authed(), "claude", None).await);
        assert_eq!(out["removed"], true);
        let (_, polled) = body(poll_inner(
            &operator(),
            &logins,
            &authed(),
            "claude",
            &attempt,
        ));
        assert_eq!(polled["state"], "cancelled");
        let entry = logins.attempts();
        assert!(
            entry.get("claude").is_some_and(|a| a.task.is_none()),
            "the aborted task was taken and awaited, not left detached"
        );
    }

    #[tokio::test]
    async fn a_label_names_one_backup_login() {
        let (_dir, logins) = logins(Some(
            r#"{"openai-chatgpt":{"type":"oauth","access":"a"},"openai-chatgpt#2":{"type":"oauth","access":"b"}}"#,
        ));
        let out = |account| {
            let logins = logins.clone();
            async move { body(logout_inner(&operator(), &logins, &authed(), "chatgpt", account).await) }
        };
        let (status, value) = out(Some("main")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
        let (status, value) = out(Some("2")).await;
        assert_eq!((status, &value["removed"]), (StatusCode::OK, &json!(true)));
        let saved = std::fs::read(logins.auth_file.as_ref().unwrap()).unwrap();
        let saved: Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(saved["openai-chatgpt"]["access"], "a");
        assert!(saved.get("openai-chatgpt#2").is_none());

        // The ChatGPT plan takes a backup login too.
        let started = start_inner(&operator(), &logins, &authed(), "chatgpt", Some("2")).await;
        let (status, value) = body(started);
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
        cancel_and_settle(&logins, OAuthProvider::ChatGptPlan).await;
    }

    #[tokio::test]
    async fn a_claude_login_starts_pending_is_pollable_and_cancels() {
        let (_dir, logins) = logins(None);
        let (status, started) =
            body(start_inner(&operator(), &logins, &authed(), "claude", None).await);
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let attempt = started["attempt_id"].as_str().unwrap().to_string();
        assert!(started["authorize_url"]
            .as_str()
            .unwrap()
            .starts_with("https://"));
        assert_eq!(started["same_machine_required"], true);

        let (_, polled) = body(poll_inner(
            &operator(),
            &logins,
            &authed(),
            "claude",
            &attempt,
        ));
        assert_eq!(polled["state"], "pending");
        let (_, listed) = body(list_inner(&operator(), &logins, &authed()).await);
        assert_eq!(listed["providers"][0]["login"]["attempt_id"], attempt);

        // A second start supersedes the first; the old id stops resolving.
        let (_, restarted) =
            body(start_inner(&operator(), &logins, &authed(), "claude", None).await);
        let newer = restarted["attempt_id"].as_str().unwrap().to_string();
        assert_ne!(newer, attempt);
        let (status, _) = body(poll_inner(
            &operator(),
            &logins,
            &authed(),
            "claude",
            &attempt,
        ));
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (_, cancelled) =
            body(cancel_inner(&operator(), &logins, &authed(), "claude", &newer).await);
        assert_eq!(cancelled["state"], "cancelled");
    }

    async fn poll_once<F: std::future::Future>(
        mut future: std::pin::Pin<&mut F>,
    ) -> std::task::Poll<F::Output> {
        std::future::poll_fn(|cx| std::task::Poll::Ready(future.as_mut().poll(cx))).await
    }

    /// Register a synthetic credential writer already inside publication
    /// custody. No callback, token endpoint, or real auth path is involved.
    async fn blocked_writer(logins: &ProviderLogins) -> std::sync::mpsc::Sender<()> {
        let publication = PublicationFence::default();
        let writer = publication.clone();
        let path = logins.auth_file.clone();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let task = tokio::spawn(async move {
            writer
                .persist(move || {
                    entered_tx.send(()).unwrap();
                    release_rx
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap();
                    ocean_oauth::store_api_key("claude-code", "synthetic", path).map(|_| ())
                })
                .await
                .map_err(|_| "write_failed")
        });
        logins.attempts().insert(
            "claude",
            Attempt {
                id: "blocked".into(),
                state: AttemptState::Pending,
                task: Some(task),
                publication,
            },
        );
        entered_rx.await.unwrap();
        release_tx
    }

    #[tokio::test]
    async fn cancellation_waits_for_publication_and_reports_only_after_settlement() {
        let (_dir, logins) = logins(None);
        let release = blocked_writer(&logins).await;
        let op = operator();
        let headers = authed();
        let cancel = cancel_inner(&op, &logins, &headers, "claude", "blocked");
        tokio::pin!(cancel);
        assert!(poll_once(cancel.as_mut()).await.is_pending());
        assert_eq!(
            logins.login_projection(OAuthProvider::Claude)["state"],
            "pending"
        );
        assert!(!logins.auth_file.as_ref().unwrap().exists());
        release.send(()).unwrap();
        let (status, value) = body(cancel.await);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            value["state"], "succeeded",
            "an already-committed login is not falsely reported as cancelled"
        );
        assert!(
            logins.auth_file.as_ref().unwrap().exists(),
            "writer settled before cancellation returned"
        );
    }

    #[tokio::test]
    async fn dropped_cancel_retains_fence_and_logout_cannot_resurrect_credentials() {
        let (_dir, logins) = logins(None);
        let release = blocked_writer(&logins).await;
        let op = operator();
        let headers = authed();
        {
            let cancel = cancel_inner(&op, &logins, &headers, "claude", "blocked");
            tokio::pin!(cancel);
            assert!(poll_once(cancel.as_mut()).await.is_pending());
        }
        assert!(logins.attempts().get("claude").unwrap().task.is_none());
        let logout = logout_inner(&op, &logins, &headers, "claude", None);
        tokio::pin!(logout);
        assert!(poll_once(logout.as_mut()).await.is_pending());
        release.send(()).unwrap();
        let (status, value) = body(logout.await);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["removed"], true);
        let root: Value =
            serde_json::from_slice(&std::fs::read(logins.auth_file.as_ref().unwrap()).unwrap())
                .unwrap();
        assert!(root.get("claude-code").is_none());
        let publication = logins.attempts().get("claude").unwrap().publication.clone();
        assert!(publication
            .persist(|| -> anyhow::Result<()> { panic!("late write after logout") })
            .await
            .is_err());
    }

    #[tokio::test]
    async fn concurrent_starts_wait_for_old_writer_and_do_not_detach_replacements() {
        let (_dir, logins) = logins(None);
        let release = blocked_writer(&logins).await;
        let op = operator();
        let headers = authed();
        let first = start_inner(&op, &logins, &headers, "claude", None);
        let second = start_inner(&op, &logins, &headers, "claude", None);
        tokio::pin!(first, second);
        assert!(poll_once(first.as_mut()).await.is_pending());
        assert!(poll_once(second.as_mut()).await.is_pending());
        assert_eq!(
            logins.login_projection(OAuthProvider::Claude)["attempt_id"],
            "blocked"
        );
        release.send(()).unwrap();
        let (status, first_result) = body(first.await);
        assert_eq!(status, StatusCode::ACCEPTED);
        let old_task = logins
            .attempts()
            .get("claude")
            .unwrap()
            .task
            .as_ref()
            .unwrap()
            .abort_handle();
        let old_fence = logins.attempts().get("claude").unwrap().publication.clone();
        let (status, second_result) = body(second.await);
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_ne!(first_result["attempt_id"], second_result["attempt_id"]);
        assert!(
            old_task.is_finished(),
            "replacement must join the prior task"
        );
        assert!(old_fence
            .persist(|| -> anyhow::Result<()> { panic!("superseded writer") })
            .await
            .is_err());
        body(logout_inner(&op, &logins, &headers, "claude", None).await);
    }

    #[tokio::test]
    async fn custody_reads_and_removals_yield_and_dropped_logout_keeps_operation_lease() {
        let (_dir, logins) = logins(Some(
            r#"{"claude-code":{"type":"oauth","access":"synthetic"}}"#,
        ));
        let path = logins.auth_file.clone().unwrap();
        let custody = ocean_providers::lock_auth_file(&path).unwrap();
        let op = operator();
        let headers = authed();
        let list = list_inner(&op, &logins, &headers);
        tokio::pin!(list);
        let started = std::time::Instant::now();
        assert!(poll_once(list.as_mut()).await.is_pending());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "status must not block the executor on custody"
        );
        {
            let logout = logout_inner(&op, &logins, &headers, "claude", None);
            tokio::pin!(logout);
            assert!(poll_once(logout.as_mut()).await.is_pending());
        }
        assert!(
            logins.operation(OAuthProvider::Claude).try_lock().is_err(),
            "blocking removal owns the operation after HTTP cancellation"
        );
        assert!(
            logins.operation(OAuthProvider::Codex).try_lock().is_ok(),
            "providers use independent operation leases"
        );
        drop(custody);
        assert_eq!(body(list.await).0, StatusCode::OK);
        let _settled = logins.operation(OAuthProvider::Claude).lock_owned().await;
        let root: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(root.get("claude-code").is_none());
    }

    #[tokio::test]
    async fn status_distinguishes_stored_block_from_env_and_native_fallback() {
        let (dir, mut logins) = logins(Some(
            r#"{"claude-code":{"type":"oauth","access":"old","refresh":"refresh","expires":1}}"#,
        ));
        let (_, initial) = body(list_inner(&operator(), &logins, &authed()).await);
        assert_eq!(initial["providers"][0]["status"], "expired");
        assert!(initial["providers"][0]["source"].is_null());
        assert_eq!(initial["providers"][0]["stored"]["refreshable"], true);
        Arc::get_mut(&mut logins)
            .unwrap()
            .provider_env
            .vars
            .insert("CLAUDE_CODE_ACCESS_TOKEN".into(), "synthetic-env".into());
        let (_, value) = body(list_inner(&operator(), &logins, &authed()).await);
        assert_eq!(value["providers"][0]["source"], "env");
        assert_eq!(value["providers"][0]["status"], "signed_in");
        assert_eq!(value["providers"][0]["stored"]["refreshable"], true);
        assert!(value["providers"][0]["expires_at_ms"].is_null());
        let env = &mut Arc::get_mut(&mut logins).unwrap().provider_env;
        env.vars.clear();
        env.vars
            .insert("CLAUDE_CONFIG_DIR".into(), dir.path().display().to_string());
        std::fs::write(dir.path().join(".credentials.json"), json!({"claudeAiOauth":{"accessToken":"synthetic-native","expiresAt":now_ms()+3_600_000,"scopes":["user:inference"]}}).to_string()).unwrap();
        let (_, value) = body(list_inner(&operator(), &logins, &authed()).await);
        assert_eq!(value["providers"][0]["source"], "claude_cli");
        assert_eq!(value["providers"][0]["status"], "signed_in");
        assert_eq!(value["providers"][0]["stored"]["present"], true);
        assert!(!value.to_string().contains("synthetic"));
        std::fs::write(logins.auth_file.as_ref().unwrap(), b"invalid json").unwrap();
        Arc::get_mut(&mut logins)
            .unwrap()
            .provider_env
            .vars
            .insert("CLAUDE_CODE_ACCESS_TOKEN".into(), "synthetic-env".into());
        let (_, value) = body(list_inner(&operator(), &logins, &authed()).await);
        assert_eq!(value["providers"][0]["status"], "signed_in");
        assert_eq!(value["providers"][0]["source"], "env");
        assert_eq!(
            value["providers"][0]["stored"]["error"],
            "auth_file_unreadable"
        );
    }

    #[test]
    fn callback_failures_log_only_fixed_classification() {
        let text = crate::turn_log::logged_by(|| {
            log_login_failure(
                OAuthProvider::Claude,
                &anyhow::anyhow!("authorization failed: callback-secret\nforged-log-entry"),
            );
        });
        assert!(text.contains("denied") && text.contains("claude"));
        assert!(
            !text.contains("callback-secret")
                && !text.contains("forged-log-entry")
                && !text.contains("authorization failed")
        );
    }
}
