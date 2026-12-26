//! Coding plans — the proxy half of web identity M3.
//!
//! Forwards the daemon's operator-only `/v1/auth/providers*` routes
//! (`platform/ocean-os/crates/ocean-daemon/src/provider_auth.rs`) for the
//! signed-in operator, attaching the daemon's Room operator key server side
//! exactly as the owner mutations do (`owner_operator_key`): read just before
//! forwarding, only when operator login is on and the session gate admitted
//! the request, never sent to the browser. With `OCEAN_SURFACE_AUTH=off` the
//! proxy cannot tell the operator from any other client and attaches nothing,
//! so the daemon keeps refusing.
//!
//! Like the rooms allowlist this is exact shapes, not a passthrough:
//!
//! - `GET    /v1/auth/providers`
//! - `POST   /v1/auth/providers/{provider}/login`
//! - `GET    /v1/auth/providers/{provider}/login/{attempt_id}`
//! - `DELETE /v1/auth/providers/{provider}/login/{attempt_id}`
//! - `POST   /v1/auth/providers/{provider}/logout`
//!
//! Login and logout may name a backup login with `?account={name}`. No other query is
//! passed on.
//!
//! The upstream request is built fresh, so the browser's Cookie, Origin and
//! Referer never reach the daemon — it refuses a request that carries them,
//! by rule.

use axum::{
    body::Bytes,
    extract::Request,
    http::{header, Method, StatusCode},
    response::{IntoResponse, Response},
};

use super::{
    daemon_unreachable_body, has_dot_segment, owner_operator_key, read_daemon_body, AppState,
};

/// Every one of these requests is bodiless; anything larger is not ours.
const BODY_LIMIT: usize = 4096;

fn is_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether `method path` is one of the five routes above.
pub(crate) fn allowed(method: &Method, path: &str) -> bool {
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if segments.len() < 3 || segments[..3] != ["v1", "auth", "providers"] {
        return false;
    }
    match (method, &segments[3..]) {
        (&Method::GET, []) => true,
        (&Method::POST, [provider, "login"]) => is_segment(provider),
        (&Method::POST, [provider, "logout"]) => is_segment(provider),
        (&Method::GET | &Method::DELETE, [provider, "login", attempt]) => {
            is_segment(provider) && is_segment(attempt)
        }
        _ => false,
    }
}

/// What goes behind the path: the name of a backup login, or nothing. `None` refuses a
/// query that is neither.
fn account_query(method: &Method, query: Option<&str>) -> Option<String> {
    let Some(query) = query else {
        return Some(String::new());
    };
    let name = query.strip_prefix("account=")?;
    let is_taken = method == Method::POST && is_segment(name);
    is_taken.then(|| format!("?account={name}"))
}

fn json_error(status: StatusCode, code: &'static str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        Bytes::from(format!(r#"{{"ok":false,"error":"{code}"}}"#)),
    )
        .into_response()
}

/// Called from `main.rs`'s `proxy_coding_plans` once the session gate has
/// admitted the request.
pub(crate) async fn forward(state: &AppState, req: Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    if has_dot_segment(&path) || !allowed(&method, &path) {
        return json_error(StatusCode::NOT_FOUND, "unknown_route");
    }
    let Some(account) = account_query(&method, req.uri().query()) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_account");
    };
    let key = match owner_operator_key(state) {
        Ok(key) => key,
        Err(_) => {
            return json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "operator_credential_unavailable",
            )
        }
    };
    if axum::body::to_bytes(req.into_body(), BODY_LIMIT)
        .await
        .is_err()
    {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large");
    }

    let url = format!("{}{path}{account}", state.daemon_url.trim_end_matches('/'));
    let mut upstream = state.http_json.request(method, &url);
    if let Some(key) = key {
        upstream = upstream.header("X-Ocean-Operator", key);
    }
    match upstream.send().await {
        Ok(resp) => {
            let status =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let bytes = match read_daemon_body(resp).await {
                Ok(bytes) => bytes,
                Err(response) => return response,
            };
            (status, [(header::CONTENT_TYPE, "application/json")], bytes).into_response()
        }
        Err(err) => (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::{account_query, allowed};
    use axum::http::Method;

    #[test]
    fn only_the_five_contract_shapes_are_forwarded() {
        for (method, path) in [
            (Method::GET, "/v1/auth/providers"),
            (Method::POST, "/v1/auth/providers/claude/login"),
            (Method::POST, "/v1/auth/providers/codex/logout"),
            (Method::GET, "/v1/auth/providers/claude/login/0123abcd"),
            (Method::DELETE, "/v1/auth/providers/claude/login/0123abcd"),
        ] {
            assert!(allowed(&method, path), "{method} {path}");
        }
        for (method, path) in [
            (Method::POST, "/v1/auth/providers"),
            (Method::DELETE, "/v1/auth/providers/claude/logout"),
            (Method::GET, "/v1/auth/providers/claude/login"),
            (Method::POST, "/v1/auth/providers/claude/login/x/y"),
            (Method::POST, "/v1/auth/providers/cl%2Fa/login"),
            (Method::POST, "/v1/auth/providers//login"),
            (Method::GET, "/v1/auth/other"),
            (Method::PUT, "/v1/auth/providers/claude/login/abc"),
        ] {
            assert!(!allowed(&method, path), "{method} {path}");
        }
    }
    #[test]
    fn only_the_name_of_a_backup_goes_along() {
        let post = |query| account_query(&Method::POST, query);
        assert_eq!(post(None).as_deref(), Some(""));
        assert_eq!(
            post(Some("account=work-2")).as_deref(),
            Some("?account=work-2")
        );
        for query in ["", "account=", "account=a&b=c", "account=a%26b", "x=1"] {
            assert_eq!(post(Some(query)), None, "{query}");
        }
        assert_eq!(account_query(&Method::GET, Some("account=work")), None);
    }
}
