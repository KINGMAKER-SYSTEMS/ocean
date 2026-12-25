use thiserror::Error;

use crate::failure::FailureClass;

#[derive(Debug, Error)]
pub enum Error {
    #[error("missing API key for provider {0}")]
    MissingApiKey(String),

    #[error("unsupported provider/api: {0}")]
    UnsupportedProvider(String),

    /// A request that has to stay on the owner's computers names a model elsewhere.
    #[error(
        "this stays on your own computers, and {provider}/{model} runs elsewhere: \
         choose a model on your own computers"
    )]
    LeavesOwnComputers { provider: String, model: String },

    /// Built only by `Error::from(reqwest::Error)`: see [`HttpError`].
    #[error("http error: {0}")]
    Http(#[source] HttpError),

    #[error("provider stream dropped: {0}")]
    StreamDropped(String),

    #[error("invalid response from provider: {0}")]
    InvalidResponse(String),

    #[error("provider returned an error (status {status}): {body}")]
    ProviderError { status: u16, body: String },

    #[error("request cancelled")]
    Cancelled,

    #[error("retried {attempts} times, last error: {source}")]
    RetryExhausted {
        attempts: u32,
        /// The wait the server stated with the last refusal, or
        /// [`crate::retry::NEVER`]. Read it with [`Error::failure`].
        retry_after: Option<std::time::Duration>,
        source: Box<Error>,
    },

    #[error("json: {0}")]
    Json(#[from] serde_json::Error),

    #[error("io: {0}")]
    Io(#[from] std::io::Error),

    #[error("{0}")]
    Other(String),
}

/// A transport failure whose request URL keeps only its scheme, host and
/// path. An HTTP error's text includes its URL, and a URL can carry a
/// credential (the Google provider sends its key as `key=` in the query), so
/// the query, fragment and user info are dropped when it is made. Its field is
/// private: only `Error::from(reqwest::Error)` builds one, so no call site can
/// skip that. It reads as the `reqwest::Error` it wraps.
#[derive(Debug)]
pub struct HttpError(reqwest::Error);

impl HttpError {
    fn new(mut error: reqwest::Error) -> Self {
        if let Some(url) = error.url_mut() {
            url.set_query(None);
            url.set_fragment(None);
            let _ = url.set_username("");
            let _ = url.set_password(None);
        }
        Self(error)
    }
}

impl std::ops::Deref for HttpError {
    type Target = reqwest::Error;

    fn deref(&self) -> &reqwest::Error {
        &self.0
    }
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for HttpError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(HttpError::new(error))
    }
}

/// Body prefix of the 503 Ocean itself reports for a local model that is
/// busy, or silent past its first-token window (see
/// [`Error::is_local_unavailable`]).
pub const LOCAL_UNAVAILABLE: &str = "local model unavailable: ";

impl Error {
    /// What failed, in a fixed vocabulary safe to log: never the provider's
    /// own text, which is attacker-influenced. It tells a stalled endpoint
    /// from an unreachable one, a refused connection or a cut stream.
    pub fn failure_kind(&self) -> &'static str {
        match self {
            Self::Http(error) if error.is_connect() && error.is_timeout() => "connect timeout",
            Self::Http(error) if error.is_connect() => "connect",
            Self::Http(error) if error.is_timeout() => "timeout",
            Self::Http(error) if error.is_body() => "body",
            Self::Http(error) if error.is_decode() => "decode",
            Self::Http(_) => "http",
            Self::ProviderError { .. } => "status",
            Self::StreamDropped(_) => "stream dropped",
            Self::InvalidResponse(_) => "invalid response",
            Self::RetryExhausted { source, .. } => source.failure_kind(),
            Self::Json(_) => "json",
            Self::Io(_) => "io",
            Self::Cancelled => "cancelled",
            Self::MissingApiKey(_)
            | Self::UnsupportedProvider(_)
            | Self::LeavesOwnComputers { .. }
            | Self::Other(_) => "other",
        }
    }

    /// The HTTP status behind a failure, when there is one.
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::ProviderError { status, .. } => Some(*status),
            Self::Http(error) => error.status().map(|status| status.as_u16()),
            Self::RetryExhausted { source, .. } => source.http_status(),
            _ => None,
        }
    }
}

impl Error {
    /// A local model that is busy at Ocean's gate or did not answer within the
    /// first-token window: a 503 whose body starts with
    /// [`LOCAL_UNAVAILABLE`]. It is an availability failure, so the turn may
    /// fail over to another local route, but sending it again to the same
    /// server only queues another copy behind the work that is already there.
    pub fn is_local_unavailable(&self) -> bool {
        matches!(
            self,
            Error::ProviderError { status: 503, body } if body.starts_with(LOCAL_UNAVAILABLE)
        )
    }

    /// Whether this error is an **availability / transient** failure — the only
    /// class for which routing to a fallback provider is appropriate (OCEAN-275).
    ///
    /// Read from [`Error::failure`]. Returns `true` for:
    /// - missing credentials ([`Error::MissingApiKey`]) — the provider can't
    ///   authenticate, so an alternate that *can* should serve the turn;
    /// - transport failures and dropped streams — the primary endpoint is
    ///   unreachable;
    /// - a rate limit or an overloaded upstream;
    /// - a spent quota, an empty balance (HTTP `402`), a rejected login or a model
    ///   outside the plan — another provider has its own account;
    /// - [`Error::RetryExhausted`] around one of these.
    ///
    /// Returns `false` for everything that is a **caller/content** problem and so
    /// would fail identically on any provider — other `4xx` (bad request, content
    /// filter, context-length), invalid/empty responses,
    /// JSON/IO errors, an unsupported provider, and cancellation. Failing those
    /// over would only duplicate the failure (and any cost) against a second
    /// provider for no benefit.
    pub fn is_retryable_availability(&self) -> bool {
        matches!(self.root(), Self::MissingApiKey(_))
            || matches!(
                self.failure().class,
                FailureClass::RateLimited
                    | FailureClass::Overloaded
                    | FailureClass::QuotaSpent
                    | FailureClass::NoBalance
                    | FailureClass::LoginRejected
                    | FailureClass::ModelUnavailable
                    | FailureClass::Interrupted
                    | FailureClass::Unreachable
            )
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Seconds until reset from a limit body: `resets_in_seconds`, or a
/// `resets_at` / `reset_at` Unix time (seconds or milliseconds).
pub(crate) fn reset_secs(json: &serde_json::Value) -> Option<u64> {
    fn find(value: &serde_json::Value, key: &str) -> Option<i64> {
        match value {
            serde_json::Value::Object(map) => map
                .get(key)
                .and_then(|v| v.as_i64().or_else(|| v.as_str()?.trim().parse().ok()))
                .or_else(|| map.values().find_map(|v| find(v, key))),
            serde_json::Value::Array(items) => items.iter().find_map(|v| find(v, key)),
            _ => None,
        }
    }
    if let Some(secs) = find(json, "resets_in_seconds").filter(|s| *s > 0) {
        return Some(secs as u64);
    }
    let at = find(json, "resets_at").or_else(|| find(json, "reset_at"))?;
    let at = if at >= 1_000_000_000_000 {
        at / 1_000
    } else {
        at
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    (at > now).then(|| (at - now) as u64)
}

#[cfg(test)]
mod tests {
    /// Only a 503 whose body starts with the local-unavailable prefix counts.
    #[test]
    fn is_local_unavailable_matches_only_the_prefixed_503() {
        let err = |status, body: &str| Error::ProviderError {
            status,
            body: body.into(),
        };
        assert!(err(503, &format!("{LOCAL_UNAVAILABLE}m is busy")).is_local_unavailable());
        assert!(!err(503, "upstream overloaded").is_local_unavailable());
        assert!(!err(503, &format!("x {LOCAL_UNAVAILABLE}")).is_local_unavailable());
        assert!(!err(500, &format!("{LOCAL_UNAVAILABLE}m")).is_local_unavailable());
        assert!(!Error::Other("local model unavailable: m".into()).is_local_unavailable());
    }

    /// A request URL can carry a credential (Google's `key=`): an HTTP
    /// error names its endpoint, never the query or user info.
    #[tokio::test]
    async fn an_http_error_carries_no_credential_from_its_url() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = closed.local_addr().expect("address").port();
        drop(closed);
        let url = format!(
            "http://user:PASSWORD@127.0.0.1:{port}/v1beta/models/m:streamGenerateContent?alt=sse&key=SECRET"
        );
        let error = reqwest::Client::new()
            .get(url)
            .send()
            .await
            .expect_err("nothing listens on a closed port");
        assert!(
            error.to_string().contains("SECRET"),
            "reqwest's own text carries it"
        );
        let error = Error::from(error);
        let text = error.to_string();
        assert!(
            !text.contains("SECRET") && !text.contains("PASSWORD"),
            "{text}"
        );
        assert!(
            text.contains("streamGenerateContent"),
            "the endpoint stays: {text}"
        );
        assert_eq!(error.failure_kind(), "connect");
        let cause = std::error::Error::source(&error).and_then(std::error::Error::source);
        assert!(
            cause.is_some(),
            "the cause (refused, DNS, TLS) stays reachable"
        );
    }

    use super::*;

    fn provider_error(status: u16) -> Error {
        Error::ProviderError {
            status,
            body: String::new(),
        }
    }

    fn exhausted(source: Error) -> Error {
        Error::RetryExhausted {
            attempts: 3,
            retry_after: None,
            source: Box::new(source),
        }
    }

    #[test]
    fn http_status_returns_the_provider_status() {
        assert_eq!(provider_error(429).http_status(), Some(429));
    }

    #[test]
    fn http_status_follows_retry_sources_recursively() {
        assert_eq!(exhausted(provider_error(503)).http_status(), Some(503));
        let nested = exhausted(exhausted(provider_error(500)));
        assert_eq!(nested.http_status(), Some(500));
        assert_eq!(exhausted(Error::Cancelled).http_status(), None);
    }

    #[test]
    fn http_status_is_none_for_errors_without_a_status() {
        for error in [
            Error::Cancelled,
            Error::Other("unknown".into()),
            Error::MissingApiKey("provider".into()),
            Error::StreamDropped("disconnected".into()),
        ] {
            assert_eq!(error.http_status(), None, "{error:?}");
        }
    }

    #[test]
    fn a_reset_at_a_time_is_read_as_a_wait() {
        let now = u64::try_from(crate::now_ms() / 1_000).unwrap();
        for at in [now + 600, (now + 600) * 1_000] {
            let secs = reset_secs(&serde_json::json!({"error": {"resets_at": at}})).unwrap();
            assert!((590..=600).contains(&secs), "{at}: {secs}");
        }
        assert_eq!(
            reset_secs(&serde_json::json!({"error": {"resets_at": now}})),
            None
        );
    }

    #[test]
    fn availability_errors_are_failover_worthy() {
        assert!(Error::MissingApiKey("anthropic".into()).is_retryable_availability());
        assert!(Error::ProviderError {
            status: 429,
            body: "rate limited".into()
        }
        .is_retryable_availability());
        assert!(Error::ProviderError {
            status: 503,
            body: "overloaded".into()
        }
        .is_retryable_availability());
    }

    #[test]
    fn user_errors_do_not_fail_over() {
        // 400 bad request — same failure on every provider.
        assert!(!Error::ProviderError {
            status: 400,
            body: "bad request".into()
        }
        .is_retryable_availability());
        // A rejected login and an empty balance: another provider has its own
        // account.
        for (status, body) in [(401, "unauthorized"), (402, "payment required")] {
            let body = body.into();
            assert!(Error::ProviderError { status, body }.is_retryable_availability());
        }
        // Content filter / unprocessable — deterministic across providers.
        assert!(!Error::ProviderError {
            status: 422,
            body: "content filtered".into()
        }
        .is_retryable_availability());
        assert!(!Error::Cancelled.is_retryable_availability());
        assert!(!Error::InvalidResponse("garbage".into()).is_retryable_availability());
    }

    #[test]
    fn retry_exhausted_classifies_by_wrapped_cause() {
        // Exhausted after repeated 503s — still availability.
        let exhausted_transient = Error::RetryExhausted {
            attempts: 3,
            retry_after: None,
            source: Box::new(Error::ProviderError {
                status: 503,
                body: "overloaded".into(),
            }),
        };
        assert!(exhausted_transient.is_retryable_availability());

        // Exhausted wrapping a non-availability cause stays non-availability.
        let exhausted_user = Error::RetryExhausted {
            attempts: 1,
            retry_after: None,
            source: Box::new(Error::InvalidResponse("garbage".into())),
        };
        assert!(!exhausted_user.is_retryable_availability());
    }
}
