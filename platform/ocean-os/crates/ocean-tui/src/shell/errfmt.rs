//! Error humanizer — turns daemon/reqwest error strings into terse, readable
//! messages for the TUI transcript and status line. Idempotent for strings that
//! are already human-readable (no "humanize(humanize(x))" corruption).

/// Marks a reason the daemon itself stated for refusing a request. It is
/// already written for a person, so it is shown as written and never
/// classified by substring: it can echo a model id containing `401`,
/// `expired` or `timeout`.
pub(crate) const DAEMON_REASON_PREFIX: &str = "daemon refused: ";

/// The daemon's stated reason in `err`, after the "turn: "/"session: " prefix
/// app.rs prepends.
fn daemon_reason(err: &str) -> Option<&str> {
    err.strip_prefix("turn: ")
        .or_else(|| err.strip_prefix("session: "))
        .unwrap_or(err)
        .strip_prefix(DAEMON_REASON_PREFIX)
}

/// Check whether `s` proves that no connection to the daemon was established.
/// Generic send failures and timeouts are deliberately excluded: once a request
/// connected, the daemon may have accepted it even if the response was lost.
fn is_connect_pattern(s: &str) -> bool {
    let lower = s.to_lowercase();
    lower.contains("connection refused")
        || lower.contains("dns error")
        || lower.contains("failed to connect")
        || lower.contains("daemon unreachable after")
}

fn is_timeout_pattern(s: &str) -> bool {
    let lower = s.to_lowercase();
    lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("deadline has elapsed")
}

fn is_uncertain_transport_pattern(s: &str) -> bool {
    let lower = s.to_lowercase();
    lower.contains("error sending request for url")
        || lower.contains("connection closed")
        || lower.contains("incomplete message")
}

/// Classify the raw error string (before prefix stripping) as connection-shaped.
/// Mirrors the combined checks inside `humanize` so that callers can pick the
/// right transcript prefix for `TurnSendFailed` without duplicating the logic.
pub(crate) fn is_connect_shaped(err: &str) -> bool {
    // A stated refusal proves the daemon answered.
    if daemon_reason(err).is_some() {
        return false;
    }
    if is_connect_pattern(err) {
        return true;
    }
    // Also check the body after stripping the "turn: "/"session: " prefix
    // that app.rs prepends.
    match err
        .strip_prefix("turn: ")
        .or_else(|| err.strip_prefix("session: "))
    {
        Some(stripped) => is_connect_pattern(stripped),
        None => false,
    }
}

/// Convert a raw error string into a human-readable message suitable for the
/// transcript or status line. Already-human strings pass through unchanged.
///
/// This generic path is also used when the turn POST acknowledgement is lost,
/// so uncertain transport errors deliberately preserve outcome-unknown copy.
pub fn humanize(err: &str) -> String {
    // ── a reason the daemon stated: shown as written ──────────────────────
    if let Some(reason) = daemon_reason(err) {
        return reason.to_string();
    }

    // ── turn: / session: prefix added by app.rs ───────────────────────────
    let body = err
        .strip_prefix("turn: ")
        .or_else(|| err.strip_prefix("session: "))
        .unwrap_or(err);

    if is_timeout_pattern(body) {
        return "request timed out; its outcome may be unknown".into();
    }
    if is_uncertain_transport_pattern(body) {
        return "connection closed before confirmation; turn outcome is unknown".into();
    }
    if is_connect_pattern(body) {
        if let Some(host) = extract_url_host(body) {
            return format!("can't reach the daemon at {host}");
        }
        return "can't reach the daemon — is it running?".into();
    }

    // ── JSON provider body: extract .error.message or .message ───────────
    // Then classify the extracted message for credentials too, so a JSON
    // body like {"error":{"message":"token_invalidated"}} still gets the
    // /login guidance instead of a bare "token_invalidated".
    if let Some(msg) = extract_json_error(body) {
        if let Some(cred) = classify_credential(&msg) {
            return cred;
        }
        return msg;
    }

    // ── credential-shaped on the stripped body ───────────────────────────
    if let Some(cred) = classify_credential(body) {
        return cred;
    }

    // ── connection-shaped on the stripped body ───────────────────────────
    if is_connect_pattern(body) {
        if let Some(host) = extract_url_host(body) {
            return format!("can't reach the daemon at {host}");
        }
        return "can't reach the daemon — is it running?".into();
    }

    // ── fallback: first 120 chars ────────────────────────────────────────
    if body.len() <= 120 {
        body.to_string()
    } else {
        body.chars().take(117).collect::<String>() + "..."
    }
}

/// Humanize an error carried by authoritative `TurnFinished(Failed)`.
///
/// Unlike a lost HTTP acknowledgement, this event proves that the daemon
/// accepted and finished the turn. Provider transport failures and timeouts are
/// therefore definitive failures, while completed tool checkpoints remain
/// durable and must not be described as having an unknown outcome.
pub fn humanize_confirmed_turn_failure(err: &str) -> String {
    let body = err
        .strip_prefix("turn: ")
        .or_else(|| err.strip_prefix("session: "))
        .unwrap_or(err);
    let lower = body.to_lowercase();

    if lower.contains("cancelled") || lower.contains("canceled") {
        return "request was cancelled; completed tool results remain saved".into();
    }
    if is_timeout_pattern(body) {
        return "provider request timed out; completed tool results remain saved".into();
    }
    if is_uncertain_transport_pattern(body) {
        return "provider connection failed; completed tool results remain saved".into();
    }

    humanize(err)
}

/// Check whether `s` matches a known credential-related pattern.
/// Returns a human-readable recovery message if it does, `None` otherwise.
fn classify_credential(s: &str) -> Option<String> {
    let lower = s.to_lowercase();
    if lower.contains("401")
        || lower.contains("unauthorized")
        || lower.contains("token_invalidated")
        || lower.contains("invalid_grant")
        || lower.contains("expired")
        || lower.contains("oauth")
        || lower.contains("authentication")
    {
        return Some("credentials look expired or revoked — run /login to reconnect".into());
    }
    if lower.contains("no credential")
        || lower.contains("not configured")
        || lower.contains("missing api key")
        || lower.contains("no api key")
    {
        return Some(
            "no credentials for this model — /login to add one, or /model to switch".into(),
        );
    }
    None
}

/// Try to extract an `error.message` or `message` field from a JSON body.
fn extract_json_error(body: &str) -> Option<String> {
    // Find a JSON object-looking region.
    let start = body.find('{')?;
    let slice = &body[start..];
    let v: serde_json::Value = serde_json::from_str(slice).ok()?;
    if let Some(msg) = v
        .pointer("/error/message")
        .or_else(|| v.pointer("/message"))
        .and_then(serde_json::Value::as_str)
    {
        let msg = msg.trim();
        if !msg.is_empty() {
            return Some(msg.to_string());
        }
    }
    None
}

/// Pull a `host:port` out of a URL string like `(http://127.0.0.1:4780/...)`.
fn extract_url_host(err: &str) -> Option<String> {
    // Find "http://" or "https://" inside the error.
    let scheme_pos = err.find("http://").or_else(|| err.find("https://"))?;
    let after_scheme = &err[scheme_pos..];
    // Scan until whitespace, ')', or end.
    let end = after_scheme
        .find(|c: char| c.is_whitespace() || c == ')' || c == ',')
        .unwrap_or(after_scheme.len());
    let url_str = &after_scheme[..end];
    // Strip the scheme prefix.
    let rest = url_str
        .strip_prefix("http://")
        .or_else(|| url_str.strip_prefix("https://"))?;
    // Take only the host:port part, drop path.
    let host_end = rest.find('/').unwrap_or(rest.len());
    Some(rest[..host_end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_patterns() {
        for input in [
            "tcp: Connection Refused by peer",
            "dns error",
            "failed to connect",
            "daemon unreachable after 3 attempts",
        ] {
            assert!(is_connect_pattern(input), "{input}");
        }
        assert!(!is_connect_pattern("connection closed"));
    }

    #[test]
    fn timeout_patterns() {
        for input in ["request Timed Out", "timeout", "deadline has elapsed"] {
            assert!(is_timeout_pattern(input), "{input}");
        }
        assert!(!is_timeout_pattern("deadline approaching"));
    }

    #[test]
    fn uncertain_transport_patterns() {
        for input in [
            "error sending request for url",
            "Connection Closed by peer",
            "incomplete message",
        ] {
            assert!(is_uncertain_transport_pattern(input), "{input}");
        }
        assert!(!is_uncertain_transport_pattern("connection refused"));
    }

    #[test]
    fn json_error_messages() {
        for (body, expected) in [
            (
                r#"{"error":{"message":" nested "},"message":"outer"}"#,
                Some("nested"),
            ),
            (r#"{"message":"outer"}"#, Some("outer")),
            (r#"{"message":"   "}"#, None),
            (
                r#"HTTP 400: {"error":{"message":"invalid"}}"#,
                Some("invalid"),
            ),
            (r#"{"message":"invalid"} trailing text"#, None),
            ("plain text", None),
        ] {
            assert_eq!(extract_json_error(body).as_deref(), expected, "{body}");
        }
    }

    #[test]
    fn url_hosts() {
        for (input, expected) in [
            ("(http://localhost)", Some("localhost")),
            ("https://example.com, retrying", Some("example.com")),
            ("http://localhost timed out", Some("localhost")),
            (
                "https://example.com:8443/v1/turns",
                Some("example.com:8443"),
            ),
            ("no URL here", None),
        ] {
            assert_eq!(extract_url_host(input).as_deref(), expected, "{input}");
        }
    }

    #[test]
    fn reqwest_url_error_has_unknown_outcome() {
        let got = humanize("error sending request for url (http://127.0.0.1:4780/v1/agent/turns): connection closed before message completed");
        assert_eq!(
            got,
            "connection closed before confirmation; turn outcome is unknown"
        );
    }

    #[test]
    fn confirmed_provider_transport_failure_is_not_unknown() {
        let got = humanize_confirmed_turn_failure(
            "provider error: error sending request for url (https://api.anthropic.com/v1/messages)",
        );
        assert_eq!(
            got,
            "provider connection failed; completed tool results remain saved"
        );
        assert!(!got.contains("unknown"));
    }

    #[test]
    fn confirmed_timeout_is_not_unknown() {
        let got = humanize_confirmed_turn_failure("provider error: request timed out");
        assert_eq!(
            got,
            "provider request timed out; completed tool results remain saved"
        );
        assert!(!got.contains("unknown"));
    }

    #[test]
    fn confirmed_cancellation_is_definitive() {
        let got = humanize_confirmed_turn_failure("provider error: request cancelled");
        assert_eq!(
            got,
            "request was cancelled; completed tool results remain saved"
        );
    }

    #[test]
    fn connection_refused() {
        let got = humanize("tcp connect error: Connection refused (os error 61)");
        assert_eq!(got, "can't reach the daemon — is it running?");
    }

    #[test]
    fn timeout() {
        let got = humanize("operation timed out");
        assert_eq!(got, "request timed out; its outcome may be unknown");
    }

    #[test]
    fn deadline_elapsed() {
        let got = humanize("deadline has elapsed");
        assert_eq!(got, "request timed out; its outcome may be unknown");
    }

    #[test]
    fn dns_error() {
        let got = humanize("dns error: failed to resolve");
        assert_eq!(got, "can't reach the daemon — is it running?");
    }

    #[test]
    fn json_provider_error_message() {
        let got = humanize(
            "turn: HTTP 500: {\"error\":{\"message\":\"rate limit exceeded\",\"code\":429}}",
        );
        assert_eq!(got, "rate limit exceeded");
    }

    #[test]
    fn json_provider_message_only() {
        let got = humanize("turn: {\"message\":\"model overloaded\"}");
        assert_eq!(got, "model overloaded");
    }

    #[test]
    fn json_no_error_field() {
        let got = humanize("turn: {\"status\":\"ok\"}");
        assert_eq!(got, "{\"status\":\"ok\"}");
    }

    #[test]
    fn a_reason_the_daemon_stated_is_shown_as_written() {
        // The id it echoes would otherwise read as a credential, timeout or
        // connection failure, and a list of choices would be cut short.
        for reason in [
            "unknown model id `qwen-20240115-timeout`; GET /v1/models lists the ids",
            "unknown model id `oauth-expired-401`",
            "model id needs its provider; pick one: mesh/qwen4-uncensored:35b-a3b-q4km@studio, \
             mesh/qwen4-uncensored:35b-a3b-q4km@studio-fast, mesh/qwen4-uncensored:35b-a3b-q4km@air",
            "connection refused by policy",
        ] {
            let err = format!("session: {DAEMON_REASON_PREFIX}{reason}");
            assert_eq!(humanize(&err), reason);
            assert!(!is_connect_shaped(&err), "{reason}");
        }
    }

    #[test]
    fn credential_401() {
        let got = humanize("turn: HTTP 401 Unauthorized");
        assert_eq!(
            got,
            "credentials look expired or revoked — run /login to reconnect"
        );
    }

    #[test]
    fn credential_token_invalidated() {
        let got = humanize("turn: token_invalidated");
        assert_eq!(
            got,
            "credentials look expired or revoked — run /login to reconnect"
        );
    }

    #[test]
    fn credential_invalid_grant() {
        let got = humanize("turn: invalid_grant");
        assert_eq!(
            got,
            "credentials look expired or revoked — run /login to reconnect"
        );
    }

    #[test]
    fn credential_oauth_expired() {
        let got = humanize("turn: oauth token expired");
        assert_eq!(
            got,
            "credentials look expired or revoked — run /login to reconnect"
        );
    }

    #[test]
    fn credential_authentication() {
        let got = humanize("turn: authentication failed");
        assert_eq!(
            got,
            "credentials look expired or revoked — run /login to reconnect"
        );
    }

    #[test]
    fn no_credential() {
        let got = humanize("turn: no credential found for provider deepseek");
        assert_eq!(
            got,
            "no credentials for this model — /login to add one, or /model to switch"
        );
    }

    #[test]
    fn not_configured() {
        let got = humanize("turn: provider not configured: glm");
        assert_eq!(
            got,
            "no credentials for this model — /login to add one, or /model to switch"
        );
    }

    #[test]
    fn missing_api_key() {
        let got = humanize("turn: missing api key for openai");
        assert_eq!(
            got,
            "no credentials for this model — /login to add one, or /model to switch"
        );
    }

    #[test]
    fn json_token_invalidated_gets_login_hint() {
        let got = humanize("turn: {\"error\":{\"message\":\"token_invalidated\"}}");
        assert_eq!(
            got,
            "credentials look expired or revoked — run /login to reconnect"
        );
    }

    #[test]
    fn json_expired_token_gets_login_hint() {
        let got = humanize("turn: HTTP 500: {\"error\":{\"message\":\"oauth token expired\"}}");
        assert_eq!(
            got,
            "credentials look expired or revoked — run /login to reconnect"
        );
    }

    #[test]
    fn json_unauthorized_gets_login_hint() {
        let got = humanize("turn: {\"message\":\"Unauthorized\"}");
        assert_eq!(
            got,
            "credentials look expired or revoked — run /login to reconnect"
        );
    }
    #[test]
    fn turn_prefix_stripped() {
        let got = humanize("turn: HTTP 401 Unauthorized");
        assert_eq!(
            got,
            "credentials look expired or revoked — run /login to reconnect"
        );
    }

    #[test]
    fn session_prefix_stripped() {
        let got = humanize("session: Connection refused (os error 61)");
        assert_eq!(got, "can't reach the daemon — is it running?");
    }

    #[test]
    fn already_human_passes_through() {
        let got = humanize("can't reach the daemon at 127.0.0.1:4780");
        assert_eq!(got, "can't reach the daemon at 127.0.0.1:4780");
    }

    #[test]
    fn short_fallback() {
        let got = humanize("something broke");
        assert_eq!(got, "something broke");
    }

    #[test]
    fn long_fallback_truncated() {
        let long = "a".repeat(200);
        let got = humanize(&long);
        assert!(got.ends_with("..."));
        assert_eq!(got.len(), 120); // 117 chars + "..."
    }

    // ── is_connect_shaped ────────────────────────────────────────────────

    #[test]
    fn is_connect_shaped_connection_refused() {
        assert!(is_connect_shaped(
            "tcp connect error: Connection refused (os error 61)"
        ));
    }

    #[test]
    fn timeout_is_not_misclassified_as_daemon_unreachable() {
        assert!(!is_connect_shaped("operation timed out"));
    }

    #[test]
    fn is_connect_shaped_dns() {
        assert!(is_connect_shaped("dns error: failed to resolve"));
    }

    #[test]
    fn is_connect_shaped_on_stripped_body() {
        assert!(is_connect_shaped(
            "session: Connection refused (os error 61)"
        ));
        assert!(is_connect_shaped("turn: dns error: failed to resolve"));
    }

    #[test]
    fn is_connect_shaped_rejects_credentials() {
        assert!(!is_connect_shaped("turn: HTTP 401 Unauthorized"));
        assert!(!is_connect_shaped("turn: token_invalidated"));
        assert!(!is_connect_shaped(
            "turn: no credential found for provider deepseek"
        ));
    }

    #[test]
    fn is_connect_shaped_rejects_decode_errors() {
        assert!(!is_connect_shaped("turn: failed to decode JSON response"));
        assert!(!is_connect_shaped("turn: HTTP 500: internal error"));
    }

    #[test]
    fn classify_credential_expired_keywords() {
        for input in [
            "HTTP 401",
            "Unauthorized",
            "token_invalidated",
            "invalid_grant",
            "session EXPIRED",
            "oauth failure",
            "Authentication failed",
        ] {
            assert_eq!(
                classify_credential(input).as_deref(),
                Some("credentials look expired or revoked — run /login to reconnect"),
                "{input}"
            );
        }
    }

    #[test]
    fn classify_credential_missing_keywords() {
        for input in [
            "no credential for openai",
            "provider not configured",
            "missing API key",
            "No API key",
        ] {
            assert_eq!(
                classify_credential(input).as_deref(),
                Some("no credentials for this model — /login to add one, or /model to switch"),
                "{input}"
            );
        }
    }

    #[test]
    fn classify_credential_unrelated_is_none() {
        assert_eq!(classify_credential("connection reset"), None);
    }

    #[test]
    fn daemon_reason_strips_prefixes() {
        assert_eq!(daemon_reason("daemon refused: busy"), Some("busy"));
        assert_eq!(daemon_reason("turn: daemon refused: busy"), Some("busy"));
        assert_eq!(daemon_reason("session: daemon refused: x"), Some("x"));
    }

    #[test]
    fn daemon_reason_without_marker_is_none() {
        assert_eq!(daemon_reason("turn: something else"), None);
        assert_eq!(daemon_reason("busy"), None);
    }
}
