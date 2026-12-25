//! Provider constants, authorize-URL builders, and token exchange.
//!
//! Mirrors OMP's `registry/oauth/{anthropic,openai-codex}.ts`. Anthropic posts
//! a JSON body; Codex posts a form body and extracts `accountId` from the
//! unsigned access-token JWT.

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Deserialize;

use crate::server::BindSpec;
use crate::util::{build_query, now_millis};
use crate::OAuthProvider;

/// Codex `originator` constant — same value `ocean-protocol`'s codex provider
/// already sends.
const CODEX_ORIGINATOR: &str = "codex_cli_rs";
/// JWT claim path carrying the ChatGPT account id.
const JWT_CLAIM_PATH: &str = "https://api.openai.com/auth";
/// Five-minute safety margin applied to Anthropic expiry (per OMP).
const ANTHROPIC_EXPIRY_MARGIN_MS: i64 = 300_000;

pub(crate) struct ProviderConsts {
    pub client_id: &'static str,
    pub authorize_url: &'static str,
    pub token_url: &'static str,
    pub scope: &'static str,
}

pub(crate) const ANTHROPIC: ProviderConsts = ProviderConsts {
    client_id: "9d1c250a-e61b-44d9-88ed-5944d1962f5e",
    authorize_url: "https://claude.ai/oauth/authorize",
    token_url: "https://api.anthropic.com/v1/oauth/token",
    scope: "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload",
};

pub(crate) const CODEX: ProviderConsts = ProviderConsts {
    client_id: "app_EMoamEEZ73f0CkXaXp7hrann",
    authorize_url: "https://auth.openai.com/oauth/authorize",
    token_url: "https://auth.openai.com/oauth/token",
    scope: "openid profile email offline_access api.connectors.read api.connectors.invoke",
};

pub(crate) const CHATGPT_PLAN: ProviderConsts = ProviderConsts {
    client_id: "dynamic_agent_client",
    authorize_url: "https://auth.openai.com/api/accounts/authorize",
    token_url: "https://auth.openai.com/api/accounts/oauth/token",
    scope: "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
};

pub(crate) fn consts(provider: OAuthProvider) -> &'static ProviderConsts {
    match provider {
        OAuthProvider::Claude => &ANTHROPIC,
        OAuthProvider::Codex => &CODEX,
        OAuthProvider::ChatGptPlan => &CHATGPT_PLAN,
    }
}

pub(crate) fn bind_spec(provider: OAuthProvider) -> BindSpec {
    match provider {
        OAuthProvider::Claude => BindSpec {
            callback_path: "/callback".into(),
            preferred_port: 54545,
            allow_fallback: true,
            fixed_redirect_uri: None,
            redirect_host: "localhost".into(),
            label: "claude".into(),
        },
        OAuthProvider::Codex => BindSpec {
            callback_path: "/auth/callback".into(),
            preferred_port: 1455,
            allow_fallback: false,
            fixed_redirect_uri: Some("http://localhost:1455/auth/callback".into()),
            redirect_host: "localhost".into(),
            label: "codex".into(),
        },
        OAuthProvider::ChatGptPlan => BindSpec {
            callback_path: "/auth/callback".into(),
            preferred_port: 0,
            allow_fallback: true,
            fixed_redirect_uri: None,
            redirect_host: "127.0.0.1".into(),
            label: "chatgpt".into(),
        },
    }
}

/// Build the provider authorize URL with PKCE + state. Param order mirrors OMP.
pub(crate) fn build_authorize_url(
    provider: OAuthProvider,
    state: &str,
    challenge: &str,
    redirect_uri: &str,
) -> String {
    let c = consts(provider);
    match provider {
        OAuthProvider::Claude => {
            let params: [(&str, &str); 8] = [
                ("code", "true"),
                ("client_id", c.client_id),
                ("response_type", "code"),
                ("redirect_uri", redirect_uri),
                ("scope", c.scope),
                ("code_challenge", challenge),
                ("code_challenge_method", "S256"),
                ("state", state),
            ];
            format!("{}?{}", c.authorize_url, build_query(&params))
        }
        OAuthProvider::Codex => {
            let params: [(&str, &str); 10] = [
                ("response_type", "code"),
                ("client_id", c.client_id),
                ("redirect_uri", redirect_uri),
                ("scope", c.scope),
                ("code_challenge", challenge),
                ("code_challenge_method", "S256"),
                ("state", state),
                ("id_token_add_organizations", "true"),
                ("codex_cli_simplified_flow", "true"),
                ("originator", CODEX_ORIGINATOR),
            ];
            format!("{}?{}", c.authorize_url, build_query(&params))
        }
        OAuthProvider::ChatGptPlan => build_chatgpt_authorize_url(
            None,
            "urn:uuid:00000000-0000-4000-8000-000000000000",
            None,
            "",
            state,
            challenge,
            redirect_uri,
        ),
    }
}

/// Build the documented Sign in with ChatGPT authorization request. New
/// registrations use OpenAI's dynamic client entry point; later logins reuse
/// the issued client id and identity hint stored with that account.
pub(crate) fn build_chatgpt_authorize_url(
    issued_client_id: Option<&str>,
    host_id: &str,
    id_token_hint: Option<&str>,
    nonce: &str,
    state: &str,
    challenge: &str,
    redirect_uri: &str,
) -> String {
    let client_id = issued_client_id.unwrap_or(CHATGPT_PLAN.client_id);
    let mut params = vec![
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("scope", CHATGPT_PLAN.scope),
        ("resource", "https://api.openai.com/v1"),
        ("state", state),
        ("nonce", nonce),
        ("code_challenge_method", "S256"),
        ("code_challenge", challenge),
        ("ext_agent_host_id", host_id),
    ];
    if issued_client_id.is_none() {
        params.push(("agent_name_hint", "Ocean"));
    }
    if let Some(id_token_hint) = id_token_hint {
        params.push(("id_token_hint", id_token_hint));
    }
    format!("{}?{}", CHATGPT_PLAN.authorize_url, build_query(&params))
}

pub(crate) struct ExchangedToken {
    pub access: String,
    pub refresh: String,
    pub expires_ms: i64,
    pub account_id: Option<String>,
    /// Provider-specific metadata kept in the same atomic auth block.
    pub metadata: Option<serde_json::Value>,
}

/// Exchange an authorization code for tokens at the given (possibly overridden)
/// token endpoint.
pub(crate) async fn exchange(
    provider: OAuthProvider,
    token_url: &str,
    code: &str,
    state: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<ExchangedToken> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    match provider {
        OAuthProvider::Claude => {
            exchange_anthropic(&client, token_url, code, state, redirect_uri, verifier).await
        }
        OAuthProvider::Codex => {
            exchange_codex(&client, token_url, code, redirect_uri, verifier).await
        }
        OAuthProvider::ChatGptPlan => {
            bail!("ChatGPT plan exchange requires its registration context")
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn exchange_chatgpt(
    token_url: &str,
    code: &str,
    callback_client_id: Option<&str>,
    expected_client_id: Option<&str>,
    redirect_uri: &str,
    verifier: &str,
    nonce: &str,
    host_id: &str,
    expected_subject: Option<&str>,
) -> Result<ExchangedToken> {
    let client_id = match expected_client_id {
        Some(expected) => {
            if callback_client_id.is_some_and(|actual| actual != expected) {
                bail!("ChatGPT account registration changed during sign-in");
            }
            expected
        }
        None => callback_client_id
            .filter(|issued| !issued.trim().is_empty() && *issued != CHATGPT_PLAN.client_id)
            .ok_or_else(|| anyhow!("ChatGPT registration did not return an issued client id"))?,
    };
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("code", code),
        ("code_verifier", verifier),
        ("redirect_uri", redirect_uri),
        ("resource", "https://api.openai.com/v1"),
    ];
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let response = client.post(token_url).form(&form).send().await?;
    check_exchange_status(OAuthProvider::ChatGptPlan, response.status())?;
    let parsed: ChatGptTokenResponse = response
        .json()
        .await
        .context("ChatGPT plan token response was not valid JSON")?;
    let scopes = parsed
        .scope
        .as_deref()
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>();
    if !scopes.contains(&"chatgpt.tokens.use.direct") {
        bail!("ChatGPT sign-in did not grant ChatGPT plan inference access");
    }
    let claims = verify_chatgpt_id_token(&client, &parsed.id_token, client_id, nonce).await?;
    if expected_subject.is_some_and(|subject| subject != claims.sub) {
        bail!("ChatGPT sign-in identity did not match the saved account");
    }
    let expires_ms = now_millis() + parsed.expires_in.saturating_mul(1000);
    let metadata = serde_json::json!({
        "client_id": client_id,
        "ext_agent_host_id": host_id,
        "issuer": claims.iss,
        "subject": claims.sub,
        "email": claims.email,
        "id_token": parsed.id_token,
        "scopes": scopes,
    });
    Ok(ExchangedToken {
        access: parsed.access_token,
        refresh: parsed.refresh_token,
        expires_ms,
        account_id: Some(claims.sub),
        metadata: Some(metadata),
    })
}

#[derive(Deserialize)]
struct ChatGptTokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
    id_token: String,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Deserialize)]
struct OpenIdConfiguration {
    issuer: String,
    jwks_uri: String,
}

#[derive(Deserialize, Debug)]
pub(crate) struct ChatGptIdClaims {
    iss: String,
    sub: String,
    aud: serde_json::Value,
    exp: usize,
    nonce: String,
    #[serde(default)]
    email: Option<String>,
}

async fn verify_chatgpt_id_token(
    client: &reqwest::Client,
    id_token: &str,
    client_id: &str,
    expected_nonce: &str,
) -> Result<ChatGptIdClaims> {
    let discovery: OpenIdConfiguration = client
        .get(format!(
            "{CHATGPT_ID_TOKEN_ISSUER}/.well-known/openid-configuration"
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    if discovery.issuer != CHATGPT_ID_TOKEN_ISSUER {
        bail!("ChatGPT identity issuer did not match the expected issuer");
    }
    let jwks_url = reqwest::Url::parse(&discovery.jwks_uri)?;
    if jwks_url.scheme() != "https" || jwks_url.host_str() != Some("auth.openai.com") {
        bail!("ChatGPT identity key endpoint was not an approved HTTPS origin");
    }
    let jwks: jsonwebtoken::jwk::JwkSet = client
        .get(jwks_url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    verify_chatgpt_id_token_with_jwks(&jwks, id_token, client_id, expected_nonce)
}

/// Trusted issuer for Sign in with ChatGPT ID tokens.
const CHATGPT_ID_TOKEN_ISSUER: &str = "https://auth.openai.com";

/// Verify a Sign in with ChatGPT ID token against a supplied key set.
///
/// Production discovery and trust policy stay in [`verify_chatgpt_id_token`]:
/// it fetches the key set from the trusted issuer over an approved HTTPS
/// origin. This seam owns only the token checks themselves — signature,
/// algorithm and key id, issuer, audience, nonce, subject and expiry — so
/// tests can drive them with locally signed fixture tokens and a fixture key
/// set. It must stay exactly as strict as the production trust policy.
pub(crate) fn verify_chatgpt_id_token_with_jwks(
    jwks: &jsonwebtoken::jwk::JwkSet,
    id_token: &str,
    client_id: &str,
    expected_nonce: &str,
) -> Result<ChatGptIdClaims> {
    use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
    let issuer = CHATGPT_ID_TOKEN_ISSUER;
    let header = decode_header(id_token)?;
    if !matches!(header.alg, Algorithm::RS256 | Algorithm::ES256) {
        bail!("ChatGPT identity token used an unsupported signing algorithm");
    }
    let kid = header
        .kid
        .as_deref()
        .ok_or_else(|| anyhow!("ChatGPT identity token had no key id"))?;
    let jwk = jwks
        .find(kid)
        .ok_or_else(|| anyhow!("ChatGPT identity signing key was not found"))?;
    let key = DecodingKey::from_jwk(jwk)?;
    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&[issuer]);
    validation.set_audience(&[client_id]);
    let token = decode::<ChatGptIdClaims>(id_token, &key, &validation)?;
    if token.claims.iss != issuer
        || token.claims.nonce != expected_nonce
        || token.claims.sub.trim().is_empty()
        || token.claims.exp <= now_millis().max(0) as usize / 1000
    {
        bail!("ChatGPT identity token claims did not match this sign-in");
    }
    let valid_audience = match &token.claims.aud {
        serde_json::Value::String(aud) => aud == client_id,
        serde_json::Value::Array(auds) => auds.iter().any(|aud| aud.as_str() == Some(client_id)),
        _ => false,
    };
    if !valid_audience {
        bail!("ChatGPT identity token audience did not match the issued client");
    }
    Ok(token.claims)
}

async fn exchange_anthropic(
    client: &reqwest::Client,
    token_url: &str,
    code: &str,
    state: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<ExchangedToken> {
    // Defensive: a manually pasted code may embed `code#state`.
    let (code, state) = split_code_fragment(code, state);

    let body = serde_json::json!({
        "grant_type": "authorization_code",
        "client_id": ANTHROPIC.client_id,
        "code": code,
        "state": state,
        "redirect_uri": redirect_uri,
        "code_verifier": verifier,
    });

    // JSON body, Content-Type set explicitly, deliberately NO Accept header.
    let resp = client
        .post(token_url)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .context("anthropic token exchange request failed")?;

    check_exchange_status(OAuthProvider::Claude, resp.status())?;

    let parsed: AnthropicTokenResponse = resp
        .json()
        .await
        .context("anthropic token response was not valid JSON")?;

    let expires_ms =
        now_millis() + parsed.expires_in.saturating_mul(1000) - ANTHROPIC_EXPIRY_MARGIN_MS;
    let account_id = parsed.account.map(|a| a.uuid);

    Ok(ExchangedToken {
        access: parsed.access_token,
        refresh: parsed.refresh_token,
        expires_ms,
        account_id,
        metadata: None,
    })
}

async fn exchange_codex(
    client: &reqwest::Client,
    token_url: &str,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<ExchangedToken> {
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", CODEX.client_id),
        ("code", code),
        ("code_verifier", verifier),
        ("redirect_uri", redirect_uri),
    ];
    // `.form()` sets Content-Type: application/x-www-form-urlencoded.
    let resp = client
        .post(token_url)
        .form(&form)
        .send()
        .await
        .context("codex token exchange request failed")?;

    check_exchange_status(OAuthProvider::Codex, resp.status())?;

    let parsed: CodexTokenResponse = resp
        .json()
        .await
        .context("codex token response was not valid JSON")?;

    let account_id = extract_account_id(&parsed.access_token)?;
    let expires_ms = now_millis() + parsed.expires_in.saturating_mul(1000);

    Ok(ExchangedToken {
        access: parsed.access_token,
        refresh: parsed.refresh_token,
        expires_ms,
        account_id: Some(account_id),
        metadata: None,
    })
}

/// Both exchange paths project only status and a fixed provider label. The
/// response body is deliberately not an input to an operator-visible error.
fn check_exchange_status(provider: OAuthProvider, status: reqwest::StatusCode) -> Result<()> {
    if status.is_success() {
        return Ok(());
    }
    let provider = match provider {
        OAuthProvider::Claude => "anthropic",
        OAuthProvider::Codex => "codex",
        OAuthProvider::ChatGptPlan => "ChatGPT",
    };
    bail!("{provider} token exchange failed: HTTP {}", status.as_u16())
}

#[derive(Deserialize)]
struct AnthropicTokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
    #[serde(default)]
    account: Option<AnthropicAccount>,
}

#[derive(Deserialize)]
struct AnthropicAccount {
    uuid: String,
    #[serde(default)]
    #[allow(dead_code)]
    email_address: Option<String>,
}

#[derive(Deserialize)]
struct CodexTokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
}

/// Split a manual-paste `code#state` artifact; keeps the original state when no
/// fragment is present or the fragment is empty.
fn split_code_fragment(code: &str, state: &str) -> (String, String) {
    if let Some(idx) = code.find('#') {
        let new_code = code[..idx].to_string();
        let fragment = &code[idx + 1..];
        let new_state = if fragment.is_empty() {
            state.to_string()
        } else {
            fragment.to_string()
        };
        (new_code, new_state)
    } else {
        (code.to_string(), state.to_string())
    }
}

/// Decode the unsigned Codex access token and read the ChatGPT account id.
fn extract_account_id(access_token: &str) -> Result<String> {
    let payload = decode_jwt_payload(access_token);
    let account_id = payload
        .as_ref()
        .and_then(|v| v.get(JWT_CLAIM_PATH))
        .and_then(|auth| auth.get("chatgpt_account_id"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    match account_id {
        Some(id) => Ok(id),
        None => Err(anyhow!("failed to extract accountId from token")),
    }
}

/// Best-effort decode of an unsigned JWT payload (base64url, padding-tolerant).
fn decode_jwt_payload(token: &str) -> Option<serde_json::Value> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let stripped = parts[1].trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD.decode(stripped).ok()?;
    serde_json::from_slice::<serde_json::Value>(&bytes).ok()
}

/// Build the Ocean auth-file block for a provider's exchanged token.
pub(crate) fn build_block(provider: OAuthProvider, token: &ExchangedToken) -> serde_json::Value {
    match provider {
        OAuthProvider::Claude => {
            if let Some(id) = &token.account_id {
                serde_json::json!({
                    "type": "oauth",
                    "access": token.access,
                    "refresh": token.refresh,
                    "expires": token.expires_ms,
                    "accountId": id,
                })
            } else {
                serde_json::json!({
                    "type": "oauth",
                    "access": token.access,
                    "refresh": token.refresh,
                    "expires": token.expires_ms,
                })
            }
        }
        OAuthProvider::Codex => {
            // Codex always carries an accountId (required at exchange time).
            let id = token
                .account_id
                .clone()
                .expect("codex tokens always carry an accountId");
            serde_json::json!({
                "type": "oauth",
                "access": token.access,
                "refresh": token.refresh,
                "expires": token.expires_ms,
                "accountId": id,
            })
        }
        OAuthProvider::ChatGptPlan => {
            let mut block = token.metadata.clone().unwrap_or_default();
            let object = block
                .as_object_mut()
                .expect("ChatGPT metadata is an object");
            object.insert("type".into(), serde_json::json!("oauth"));
            object.insert("access".into(), serde_json::json!(token.access));
            object.insert("refresh".into(), serde_json::json!(token.refresh));
            object.insert("expires".into(), serde_json::json!(token.expires_ms));
            block
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bind_spec, build_authorize_url, build_block, build_chatgpt_authorize_url,
        check_exchange_status, consts, decode_jwt_payload, extract_account_id, split_code_fragment,
        verify_chatgpt_id_token_with_jwks, ChatGptIdClaims, ExchangedToken, Result, CHATGPT_PLAN,
        CODEX,
    };
    use crate::util::query_get;
    use crate::OAuthProvider;
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use jsonwebtoken::jwk::JwkSet;
    use serde_json::{json, Value};

    fn query_of(url: &str) -> &str {
        url.split_once('?').map(|(_, q)| q).unwrap_or("")
    }

    #[test]
    fn token_exchange_failures_report_only_fixed_provider_and_http_status() {
        for (provider, label) in [
            (OAuthProvider::Claude, "anthropic"),
            (OAuthProvider::Codex, "codex"),
        ] {
            for status in [400, 401, 503] {
                let error =
                    check_exchange_status(provider, reqwest::StatusCode::from_u16(status).unwrap())
                        .unwrap_err();
                // Exact fixed output: the projection has no body/token input.
                assert!(
                    error.to_string() == format!("{label} token exchange failed: HTTP {status}")
                );
            }
            assert!(check_exchange_status(provider, reqwest::StatusCode::OK).is_ok());
        }
    }

    // ---- manual-paste `code#state` splitting --------------------------------

    #[test]
    fn split_code_fragment_with_fragment_splits_code_and_state() {
        let (code, state) = split_code_fragment("abc#xyz", "original-state");
        assert_eq!(code, "abc");
        assert_eq!(state, "xyz");
    }

    #[test]
    fn split_code_fragment_without_fragment_keeps_code_and_original_state() {
        let (code, state) = split_code_fragment("abc", "original-state");
        assert_eq!(code, "abc");
        assert_eq!(state, "original-state");
    }

    #[test]
    fn split_code_fragment_with_empty_fragment_keeps_original_state() {
        let (code, state) = split_code_fragment("abc#", "original-state");
        assert_eq!(code, "abc");
        assert_eq!(state, "original-state");
    }

    #[test]
    fn split_code_fragment_with_leading_hash_empties_code_and_uses_fragment() {
        let (code, state) = split_code_fragment("#xyz", "original-state");
        assert_eq!(code, "");
        assert_eq!(state, "xyz");
    }

    #[test]
    fn split_code_fragment_splits_only_at_the_first_hash() {
        let (code, state) = split_code_fragment("a#b#c", "original-state");
        assert_eq!(code, "a");
        assert_eq!(state, "b#c");
    }

    // ---- #2 authorize URLs -------------------------------------------------

    #[test]
    fn claude_authorize_url_has_all_required_params() {
        let url = build_authorize_url(
            OAuthProvider::Claude,
            "STATER",
            "CHA1",
            "http://localhost:54545/callback",
        );
        assert!(
            url.starts_with("https://claude.ai/oauth/authorize?"),
            "{url}"
        );
        let q = query_of(&url);
        assert_eq!(query_get(q, "code"), Some("true".to_string()));
        assert_eq!(
            query_get(q, "client_id"),
            Some("9d1c250a-e61b-44d9-88ed-5944d1962f5e".to_string())
        );
        assert_eq!(query_get(q, "response_type"), Some("code".to_string()));
        assert_eq!(
            query_get(q, "redirect_uri"),
            Some("http://localhost:54545/callback".to_string())
        );
        assert_eq!(query_get(q, "code_challenge"), Some("CHA1".to_string()));
        assert_eq!(
            query_get(q, "code_challenge_method"),
            Some("S256".to_string())
        );
        assert_eq!(query_get(q, "state"), Some("STATER".to_string()));

        // The full 6-scope string, decoded back to the exact constant.
        let scope = query_get(q, "scope").expect("scope present");
        assert_eq!(scope, consts(OAuthProvider::Claude).scope);
        assert_eq!(
            scope.split_whitespace().count(),
            6,
            "expected 6 scopes: {scope}"
        );

        // Scopes are percent-encoded in the raw query (space -> %20, colon -> %3A).
        assert!(q.contains("user%3Asessions%3Aclaude_code"), "raw q: {q}");
        assert!(q.contains("org%3Acreate_api_key%20"), "raw q: {q}");
    }

    #[test]
    fn codex_authorize_url_has_all_required_params() {
        let url = build_authorize_url(
            OAuthProvider::Codex,
            "ST",
            "CHA2",
            "http://localhost:1455/auth/callback",
        );
        assert!(
            url.starts_with("https://auth.openai.com/oauth/authorize?"),
            "{url}"
        );
        let q = query_of(&url);
        assert_eq!(query_get(q, "response_type"), Some("code".to_string()));
        assert_eq!(
            query_get(q, "client_id"),
            Some("app_EMoamEEZ73f0CkXaXp7hrann".to_string())
        );
        assert_eq!(
            query_get(q, "redirect_uri"),
            Some("http://localhost:1455/auth/callback".to_string())
        );
        assert_eq!(query_get(q, "code_challenge"), Some("CHA2".to_string()));
        assert_eq!(
            query_get(q, "code_challenge_method"),
            Some("S256".to_string())
        );
        assert_eq!(query_get(q, "state"), Some("ST".to_string()));
        assert_eq!(
            query_get(q, "id_token_add_organizations"),
            Some("true".to_string())
        );
        assert_eq!(
            query_get(q, "codex_cli_simplified_flow"),
            Some("true".to_string())
        );
        assert_eq!(query_get(q, "originator"), Some("codex_cli_rs".to_string()));

        let scope = query_get(q, "scope").expect("scope present");
        assert_eq!(scope, CODEX.scope);
        assert!(scope.contains("offline_access"));
    }

    #[test]
    fn chatgpt_plan_authorize_url_uses_issued_registration_and_public_resource() {
        let first = build_chatgpt_authorize_url(
            None,
            "urn:uuid:host",
            None,
            "nonce-value",
            "state-value",
            "challenge-value",
            "http://127.0.0.1:4567/auth/callback",
        );
        assert!(first.starts_with("https://auth.openai.com/api/accounts/authorize?"));
        let query = query_of(&first);
        assert_eq!(
            query_get(query, "client_id").as_deref(),
            Some("dynamic_agent_client")
        );
        assert_eq!(
            query_get(query, "resource").as_deref(),
            Some("https://api.openai.com/v1")
        );
        assert_eq!(
            query_get(query, "ext_agent_host_id").as_deref(),
            Some("urn:uuid:host")
        );
        assert_eq!(
            query_get(query, "agent_name_hint").as_deref(),
            Some("Ocean")
        );
        assert_eq!(query_get(query, "nonce").as_deref(), Some("nonce-value"));
        assert_eq!(
            query_get(query, "scope").as_deref(),
            Some(CHATGPT_PLAN.scope)
        );
        assert_eq!(
            query_get(query, "redirect_uri").as_deref(),
            Some("http://127.0.0.1:4567/auth/callback")
        );

        let returning = build_chatgpt_authorize_url(
            Some("issued-client"),
            "urn:uuid:host",
            Some("saved-id-token"),
            "nonce-value",
            "state-value",
            "challenge-value",
            "http://127.0.0.1:4567/auth/callback",
        );
        let query = query_of(&returning);
        assert_eq!(
            query_get(query, "client_id").as_deref(),
            Some("issued-client")
        );
        assert_eq!(
            query_get(query, "id_token_hint").as_deref(),
            Some("saved-id-token")
        );
        assert_eq!(query_get(query, "agent_name_hint"), None);
    }

    #[test]
    fn authorize_url_param_order_is_stable() {
        // Order mirrors OMP; verify by raw key positions.
        let url = build_authorize_url(
            OAuthProvider::Claude,
            "S",
            "C",
            "http://localhost:1/callback",
        );
        let q = query_of(&url);
        let pos = |key: &str| {
            q.find(&format!("{key}="))
                .unwrap_or_else(|| panic!("missing {key} in {q}"))
        };
        assert!(pos("code") < pos("client_id"));
        assert!(pos("client_id") < pos("response_type"));
        assert!(pos("response_type") < pos("redirect_uri"));
        assert!(pos("redirect_uri") < pos("scope"));
        assert!(pos("scope") < pos("code_challenge"));
        assert!(pos("code_challenge") < pos("code_challenge_method"));
        assert!(pos("code_challenge_method") < pos("state"));
    }

    // ---- #5 JWT accountId extraction --------------------------------------

    fn jwt(payload: &Value) -> String {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
        let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(payload).unwrap());
        let sig = URL_SAFE_NO_PAD.encode(b"sig");
        format!("{header}.{body}.{sig}")
    }

    #[test]
    fn extract_account_id_reads_chatgpt_claim() {
        let token = jwt(&json!({
            "https://api.openai.com/auth": { "chatgpt_account_id": "acct_abc-123" }
        }));
        assert_eq!(extract_account_id(&token).unwrap(), "acct_abc-123");
    }

    #[test]
    fn decode_jwt_payload_strips_trailing_base64_padding() {
        // Some issuers emit standard base64 (with '=' padding). The decoder
        // trims it before URL_SAFE_NO_PAD decoding — verify that path.
        let payload = serde_json::to_vec(
            &json!({"sub":"u","https://api.openai.com/auth":{"chatgpt_account_id":"a"}}),
        )
        .unwrap();
        let unpadded = URL_SAFE_NO_PAD.encode(&payload);
        // Reconstruct the correct padded form for this payload length.
        let padded = match unpadded.len() % 4 {
            2 => format!("{unpadded}=="),
            3 => format!("{unpadded}="),
            _ => unpadded.clone(),
        };
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
        let token = format!("{header}.{padded}.");
        let v = decode_jwt_payload(&token).expect("decodes despite padding");
        assert_eq!(v["https://api.openai.com/auth"]["chatgpt_account_id"], "a");
    }

    #[test]
    fn extract_account_id_missing_claim_is_error() {
        let token = jwt(&json!({ "sub": "u1" }));
        let err = extract_account_id(&token).unwrap_err();
        assert!(
            err.to_string()
                .contains("failed to extract accountId from token"),
            "err: {err}"
        );
    }

    #[test]
    fn extract_account_id_empty_value_is_error() {
        let token = jwt(&json!({
            "https://api.openai.com/auth": { "chatgpt_account_id": "" }
        }));
        assert!(extract_account_id(&token).is_err());
    }

    #[test]
    fn extract_account_id_malformed_token_is_error() {
        assert!(extract_account_id("only.two").is_err()); // not 3 segments
        assert!(extract_account_id("not-a-jwt").is_err());
    }

    // ---- #7 build_block ----------------------------------------------------

    fn token(access: &str, expires: i64, account: Option<&str>) -> ExchangedToken {
        ExchangedToken {
            access: access.to_string(),
            refresh: "rt".to_string(),
            expires_ms: expires,
            account_id: account.map(str::to_string),
            metadata: None,
        }
    }

    #[test]
    fn codex_block_always_has_account_id() {
        let blk = build_block(
            OAuthProvider::Codex,
            &token("a", 1_700_000_000_000i64, Some("acct_x")),
        );
        assert_eq!(blk["type"], "oauth");
        assert_eq!(blk["access"], "a");
        assert_eq!(blk["refresh"], "rt");
        assert_eq!(blk["expires"], json!(1_700_000_000_000i64));
        assert_eq!(blk["accountId"], "acct_x");
    }

    #[test]
    fn claude_block_omits_account_id_when_absent() {
        let blk = build_block(OAuthProvider::Claude, &token("a", 42, None));
        assert_eq!(blk["type"], "oauth");
        assert_eq!(blk["access"], "a");
        assert_eq!(blk["refresh"], "rt");
        assert_eq!(blk["expires"], json!(42));
        assert!(
            blk.get("accountId").is_none(),
            "claude block must omit accountId when absent: {blk}"
        );
    }

    #[test]
    fn chatgpt_block_keeps_issued_registration_and_verified_account_metadata() {
        let mut token = token("access", 1234, Some("verified-subject"));
        token.metadata = Some(json!({
            "client_id": "issued-client",
            "ext_agent_host_id": "urn:uuid:host",
            "subject": "verified-subject",
            "id_token": "verified-id-token",
            "scopes": ["chatgpt.tokens.use.direct"]
        }));
        let block = build_block(OAuthProvider::ChatGptPlan, &token);
        assert_eq!(block["type"], "oauth");
        assert_eq!(block["client_id"], "issued-client");
        assert_eq!(block["subject"], "verified-subject");
        assert_eq!(block["id_token"], "verified-id-token");
        assert_eq!(block["access"], "access");
        assert_eq!(block["refresh"], "rt");
    }

    #[test]
    fn claude_block_includes_account_id_when_present() {
        let blk = build_block(OAuthProvider::Claude, &token("a", 42, Some("acct_y")));
        assert_eq!(blk["accountId"], "acct_y");
        assert_eq!(blk["expires"], json!(42));
    }

    #[test]
    fn build_block_expires_passes_through_verbatim() {
        for expires in [0i64, -1, 1_700_000_000_000, i64::MAX] {
            let blk = build_block(OAuthProvider::Claude, &token("a", expires, None));
            assert_eq!(blk["expires"], json!(expires), "expires not passed through");
        }
    }

    // ---- ChatGPT ID-token verification ------------------------------------
    //
    // Locally signed fixtures: no credentials, no network, no provider access.
    // Two pre-generated ES256 (P-256) private keys in PKCS#8 DER. `SIGNING_KEY_DER`
    // publishes the `kid="signing-key"` entry of the fixture JWKS; `OTHER_KEY_DER`
    // never appears in it, so tokens it signs fail signature verification with
    // a present kid.

    /// ES256 private key (PKCS#8 DER, prime256v1). Test fixture only — never
    /// used anywhere outside this module.
    const SIGNING_KEY_DER: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQglLw2zstg-UHtlALCE5Dnp-ifIqEJa8K5t1afCmhK5yihRANCAATSyzQFfPe2lg9PV2zQSPmV2JMtrVx3UDVm-K5YfxZYR0pH-ynian71UsSrkpRHyQ34-6hF-DA8h7iu9WT9bHnE";
    /// A second ES256 private key (PKCS#8 DER), not published in the JWKS.
    const OTHER_KEY_DER: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgYBybZGGTCWi63C95jrxMjwT3Ym8FbaI9d3dcB4rvWQihRANCAATFbC1y0Ucvu9Vh0Ffr52ap2JrD6Bej_ndoRoX4xY2-YB6E7DBxMTbJjzHBqOrSkCPPuNPnucwD9nAVVsnucjWX";

    const KID: &str = "signing-key";
    const CLIENT_ID: &str = "app_local_test_client";
    const ISSUER: &str = "https://auth.openai.com";
    const NONCE: &str = "nonce-1234567890abcdef";

    fn now_secs() -> i64 {
        crate::util::now_millis().max(0) / 1000
    }

    /// Fixture key set: one ES256 public JWK with `kid = "signing-key"`.
    fn fixture_jwks() -> JwkSet {
        let encoding_key =
            jsonwebtoken::EncodingKey::from_ec_der(&decode_fixture_b64(SIGNING_KEY_DER));
        let mut jwk = jsonwebtoken::jwk::Jwk::from_encoding_key(
            &encoding_key,
            jsonwebtoken::Algorithm::ES256,
        )
        .expect("fixture JWK derives from the fixture key");
        jwk.common.key_id = Some(KID.to_string());
        JwkSet { keys: vec![jwk] }
    }

    fn decode_fixture_b64(input: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD
            .decode(input)
            .expect("fixture key bytes decode")
    }

    /// Sign fixture claims with the given key and return the compact JWT.
    fn sign_fixture(claims: &Value, key_der: &str, kid: &str) -> String {
        let key = jsonwebtoken::EncodingKey::from_ec_der(&decode_fixture_b64(key_der));
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
        header.kid = Some(kid.to_string());
        jsonwebtoken::encode(&header, claims, &key).expect("fixture token signs")
    }

    /// Well-formed claims for one successful verification, as raw JSON.
    fn claims_json(iss: &str, sub: &str, aud: Value, exp: i64, nonce: &str) -> Value {
        json!({
            "iss": iss,
            "sub": sub,
            "aud": aud,
            "exp": exp,
            "nonce": nonce,
            "email": "fixture@example.test",
        })
    }

    /// A valid token: current expiry, matching issuer/audience/nonce/subject.
    fn valid_claims() -> Value {
        claims_json(
            ISSUER,
            "user|local-fixture",
            json!(CLIENT_ID),
            now_secs() + 600,
            NONCE,
        )
    }

    fn verify(jwks: &JwkSet, token: &str) -> Result<ChatGptIdClaims> {
        verify_chatgpt_id_token_with_jwks(jwks, token, CLIENT_ID, NONCE)
    }

    #[test]
    fn chatgpt_id_token_valid_string_audience_is_accepted() {
        let claims = verify(
            &fixture_jwks(),
            &sign_fixture(&valid_claims(), SIGNING_KEY_DER, KID),
        )
        .expect("valid token verifies");
        assert_eq!(claims.iss, ISSUER);
        assert_eq!(claims.sub, "user|local-fixture");
        assert_eq!(claims.email.as_deref(), Some("fixture@example.test"));
    }

    #[test]
    fn chatgpt_id_token_valid_array_audience_is_accepted() {
        let claims = claims_json(
            ISSUER,
            "user|local-fixture",
            json!(["https://api.openai.com/v1", CLIENT_ID]),
            now_secs() + 600,
            NONCE,
        );
        verify(
            &fixture_jwks(),
            &sign_fixture(&claims, SIGNING_KEY_DER, KID),
        )
        .expect("array audience containing the client verifies");
    }

    #[test]
    fn chatgpt_id_token_array_audience_without_client_is_rejected() {
        let claims = claims_json(
            ISSUER,
            "user|local-fixture",
            json!(["https://api.openai.com/v1", "other-client"]),
            now_secs() + 600,
            NONCE,
        );
        let err = verify(
            &fixture_jwks(),
            &sign_fixture(&claims, SIGNING_KEY_DER, KID),
        )
        .expect_err("audience must contain the issued client");
        assert!(
            err.to_string().to_lowercase().contains("audience"),
            "expected an audience rejection, got: {err}"
        );
    }

    #[test]
    fn chatgpt_id_token_wrong_nonce_is_rejected() {
        let mut claims = valid_claims();
        claims["nonce"] = json!("a-completely-different-nonce");
        let err = verify(
            &fixture_jwks(),
            &sign_fixture(&claims, SIGNING_KEY_DER, KID),
        )
        .expect_err("nonce mismatch must fail");
        assert!(
            err.to_string().contains("did not match this sign-in"),
            "expected the claims-mismatch rejection, got: {err}"
        );
    }

    #[test]
    fn chatgpt_id_token_wrong_issuer_is_rejected() {
        let mut claims = valid_claims();
        claims["iss"] = json!("https://evil.example.test");
        let err = verify(
            &fixture_jwks(),
            &sign_fixture(&claims, SIGNING_KEY_DER, KID),
        )
        .expect_err("issuer mismatch must fail");
        // jsonwebtoken's Validation rejects the issuer first; the crate-level
        // redundant check would also catch it. Either way it must be an error.
        assert!(
            err.to_string().contains("InvalidIssuer")
                || err.to_string().contains("claims did not match"),
            "expected an issuer rejection, got: {err}"
        );
    }

    #[test]
    fn chatgpt_id_token_wrong_audience_is_rejected() {
        let mut claims = valid_claims();
        claims["aud"] = json!("app_someone_else");
        let err = verify(
            &fixture_jwks(),
            &sign_fixture(&claims, SIGNING_KEY_DER, KID),
        )
        .expect_err("audience mismatch must fail");
        assert!(
            err.to_string().contains("InvalidAudience")
                || err.to_string().contains("did not match the issued client"),
            "expected an audience rejection, got: {err}"
        );
    }

    #[test]
    fn chatgpt_id_token_empty_subject_is_rejected() {
        let claims = claims_json(ISSUER, "", json!(CLIENT_ID), now_secs() + 600, NONCE);
        let err = verify(
            &fixture_jwks(),
            &sign_fixture(&claims, SIGNING_KEY_DER, KID),
        )
        .expect_err("empty subject must fail");
        assert!(
            err.to_string().contains("claims did not match"),
            "expected the claims-mismatch rejection, got: {err}"
        );
    }

    #[test]
    fn chatgpt_id_token_whitespace_subject_is_rejected() {
        let claims = claims_json(ISSUER, "   ", json!(CLIENT_ID), now_secs() + 600, NONCE);
        verify(
            &fixture_jwks(),
            &sign_fixture(&claims, SIGNING_KEY_DER, KID),
        )
        .expect_err("whitespace-only subject must fail");
    }

    #[test]
    fn chatgpt_id_token_expired_token_is_rejected() {
        let claims = claims_json(
            ISSUER,
            "user|local-fixture",
            json!(CLIENT_ID),
            now_secs() - 3600,
            NONCE,
        );
        let err = verify(
            &fixture_jwks(),
            &sign_fixture(&claims, SIGNING_KEY_DER, KID),
        )
        .expect_err("expired token must fail");
        assert!(
            err.to_string().contains("ExpiredSignature"),
            "expected an expiry rejection, got: {err}"
        );
    }

    #[test]
    fn chatgpt_id_token_unknown_kid_is_rejected() {
        let token = sign_fixture(&valid_claims(), SIGNING_KEY_DER, "kid-not-in-jwks");
        let err = verify(&fixture_jwks(), &token)
            .expect_err("unknown key id must fail before any signature check");
        assert!(
            err.to_string().contains("signing key was not found"),
            "expected the unknown-kid rejection, got: {err}"
        );
    }

    #[test]
    fn chatgpt_id_token_invalid_signature_is_rejected() {
        // Signed by a key that is not in the JWKS, but carrying the present kid.
        let token = sign_fixture(&valid_claims(), OTHER_KEY_DER, KID);
        let err =
            verify(&fixture_jwks(), &token).expect_err("signature from a different key must fail");
        assert!(
            err.to_string().contains("InvalidSignature"),
            "expected a signature rejection, got: {err}"
        );
    }

    #[test]
    fn chatgpt_id_token_unsupported_algorithm_is_rejected() {
        // HS256 with the same kid: the algorithm gate must fire before the
        // symmetric key is even tried against the EC JWK.
        let secret = b"fixture-hmac-secret-not-a-credential";
        let key = jsonwebtoken::EncodingKey::from_secret(secret);
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
        header.kid = Some(KID.to_string());
        let token = jsonwebtoken::encode(&header, &valid_claims(), &key).unwrap();
        let err = verify(&fixture_jwks(), &token)
            .expect_err("HS256 must be rejected by the algorithm allow-list");
        assert!(
            err.to_string().contains("unsupported signing algorithm"),
            "expected the algorithm rejection, got: {err}"
        );
    }

    #[test]
    fn bind_spec_claude_prefers_54545_with_fallback() {
        let s = bind_spec(OAuthProvider::Claude);
        assert_eq!(s.callback_path, "/callback");
        assert_eq!(s.preferred_port, 54545);
        assert!(s.allow_fallback);
        assert_eq!(s.fixed_redirect_uri, None);
        assert_eq!(s.redirect_host, "localhost");
        assert_eq!(s.label, "claude");
    }

    #[test]
    fn bind_spec_codex_is_fixed_1455_redirect_without_fallback() {
        let s = bind_spec(OAuthProvider::Codex);
        assert_eq!(s.callback_path, "/auth/callback");
        assert_eq!(s.preferred_port, 1455);
        assert!(!s.allow_fallback);
        assert_eq!(
            s.fixed_redirect_uri.as_deref(),
            Some("http://localhost:1455/auth/callback")
        );
        assert_eq!(s.redirect_host, "localhost");
        assert_eq!(s.label, "codex");
    }

    #[test]
    fn bind_spec_chatgpt_plan_uses_ephemeral_port_on_loopback_ip() {
        let s = bind_spec(OAuthProvider::ChatGptPlan);
        assert_eq!(s.callback_path, "/auth/callback");
        assert_eq!(s.preferred_port, 0);
        assert!(s.allow_fallback);
        assert_eq!(s.fixed_redirect_uri, None);
        assert_eq!(s.redirect_host, "127.0.0.1");
        assert_eq!(s.label, "chatgpt");
    }

    #[test]
    fn bind_spec_fixed_redirect_disallows_fallback_and_matches_port_and_path() {
        for provider in [
            OAuthProvider::Claude,
            OAuthProvider::Codex,
            OAuthProvider::ChatGptPlan,
        ] {
            let s = bind_spec(provider);
            if let Some(uri) = &s.fixed_redirect_uri {
                assert!(
                    !s.allow_fallback,
                    "{} fixed redirect allows fallback",
                    s.label
                );
                assert!(uri.contains(&s.preferred_port.to_string()), "{uri}");
                assert!(uri.contains(&s.callback_path), "{uri}");
            }
        }
    }
}
