//! Job-scoped, loopback-only provider egress prerequisite. This broker is not
//! a worker launcher and must not be exposed until the worker sandbox is proven.
use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{header, Method, Request, Response, StatusCode},
    routing::any,
    Router,
};
use futures::StreamExt;
use sha2::{Digest, Sha256};
use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Semaphore, task::JoinHandle};
use tokio_util::sync::CancellationToken;

const MAX_REQUEST: usize = 2 * 1024 * 1024;
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
const MAX_DISTINCT_REQUESTS: usize = 128;
const REQUEST_DEADLINE: Duration = Duration::from_secs(180);

/// One fixed provider route. Codex subscription OAuth and Cursor remain
/// unavailable until their local endpoint overrides and credentials are proven.
#[derive(Clone, Copy)]
pub enum ProviderRoute {
    AnthropicMessages,
    OpenAiResponses,
}

/// Real provider credential, deliberately not Debug or Clone.
pub struct ProviderCredential {
    route: ProviderRoute,
    secret: String,
}
impl ProviderCredential {
    pub fn new(route: ProviderRoute, secret: String) -> Result<Self, &'static str> {
        if secret.is_empty()
            || secret.len() > 8192
            || !secret.bytes().all(|b| (0x21..=0x7e).contains(&b))
        {
            return Err("invalid provider credential");
        }
        Ok(Self { route, secret })
    }
}
struct BrokerState {
    route: ProviderRoute,
    secret: String,
    capability: String,
    client: reqwest::Client,
    upstream: String,
    in_flight: Arc<Semaphore>,
    seen_requests: Mutex<std::collections::HashSet<[u8; 32]>>,
    cancel: CancellationToken,
}

/// The handle owns the listener and cancels all active requests on drop.
/// Its random capability may be passed to the confined worker, but its real
/// credential is never passed to the worker or exposed through this API.
pub struct ProviderBroker {
    addr: SocketAddr,
    // Seatbelt localhost:<port> also permits ::1; reserve that endpoint so
    // it cannot coincide with an unrelated IPv6 service.
    _ipv6_guard: tokio::net::TcpListener,
    capability: String,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}
impl ProviderBroker {
    pub async fn start(credential: ProviderCredential) -> Result<Self, &'static str> {
        // Seatbelt's localhost:<port> grant also covers link-local and other
        // loopback addresses. Reserving just 127.0.0.1 and ::1 does not fence
        // the entire port, especially if loopback aliases change. No real
        // worker may rely on this broker until the full address space is
        // atomically reserved or an equivalent kernel boundary is proven.
        if !complete_loopback_port_exclusivity_is_proven() {
            return Err("provider broker loopback exclusivity unavailable");
        }
        let upstream = match credential.route {
            ProviderRoute::AnthropicMessages => "https://api.anthropic.com/v1/messages",
            ProviderRoute::OpenAiResponses => "https://api.openai.com/v1/responses",
        };
        Self::start_inner(credential, upstream.to_owned(), true).await
    }
    async fn start_inner(
        credential: ProviderCredential,
        upstream: String,
        https_only: bool,
    ) -> Result<Self, &'static str> {
        let client = reqwest::Client::builder()
            .https_only(https_only)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(10))
            .timeout(REQUEST_DEADLINE)
            .build()
            .map_err(|_| "provider client unavailable")?;
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| "broker unavailable")?;
        let addr = listener.local_addr().map_err(|_| "broker unavailable")?;
        let ipv6_guard = tokio::net::TcpListener::bind((Ipv6Addr::LOCALHOST, addr.port()))
            .await
            .map_err(|_| "broker IPv6 reservation unavailable")?;
        let capability = uuid::Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        let state = Arc::new(BrokerState {
            route: credential.route,
            secret: credential.secret,
            capability: capability.clone(),
            client,
            upstream,
            in_flight: Arc::new(Semaphore::new(1)),
            seen_requests: Mutex::new(std::collections::HashSet::new()),
            cancel: cancel.clone(),
        });
        let app = Router::new().fallback(any(handle)).with_state(state);
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            addr,
            _ipv6_guard: ipv6_guard,
            capability,
            cancel,
            task,
        })
    }
    pub fn address(&self) -> SocketAddr {
        self.addr
    }
    pub fn worker_capability(&self) -> &str {
        &self.capability
    }
}
// Deliberately fail closed until the launcher has a tested OS-level guard
// for all loopback aliases, including addresses added after broker startup.
fn complete_loopback_port_exclusivity_is_proven() -> bool {
    false
}

impl Drop for ProviderBroker {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.task.abort();
    }
}

fn fixed(status: StatusCode) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from("provider broker unavailable"))
        .expect("fixed response")
}
async fn handle(State(state): State<Arc<BrokerState>>, request: Request<Body>) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let expected_path = match state.route {
        ProviderRoute::AnthropicMessages => "/v1/messages",
        ProviderRoute::OpenAiResponses => "/v1/responses",
    };
    let auth_name = match state.route {
        ProviderRoute::AnthropicMessages => "x-api-key",
        ProviderRoute::OpenAiResponses => "authorization",
    };
    let expected_auth = match state.route {
        ProviderRoute::AnthropicMessages => state.capability.clone(),
        ProviderRoute::OpenAiResponses => format!("Bearer {}", state.capability),
    };
    if parts.method != Method::POST
        || parts.uri.path() != expected_path
        || parts.uri.query().is_some()
        || parts.headers.get(auth_name).and_then(|v| v.to_str().ok())
            != Some(expected_auth.as_str())
        || parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            != Some("application/json")
    {
        return fixed(StatusCode::FORBIDDEN);
    }
    let permit = match state.in_flight.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => return fixed(StatusCode::TOO_MANY_REQUESTS),
    };
    let body = match tokio::select! { _ = state.cancel.cancelled() => return fixed(StatusCode::SERVICE_UNAVAILABLE), b = tokio::time::timeout(REQUEST_DEADLINE, to_bytes(body, MAX_REQUEST)) => b }
    {
        Ok(Ok(b)) => b,
        Ok(Err(_)) => return fixed(StatusCode::PAYLOAD_TOO_LARGE),
        Err(_) => return fixed(StatusCode::REQUEST_TIMEOUT),
    };
    // Record before network I/O. Even an uncertain or canceled request cannot
    // be reissued byte-for-byte within this broker's lifetime. This is not a
    // semantic replay detector or a substitute for the durable job claim.
    let fingerprint: [u8; 32] = Sha256::digest(&body).into();
    {
        let mut seen = match state.seen_requests.lock() {
            Ok(seen) => seen,
            Err(_) => return fixed(StatusCode::SERVICE_UNAVAILABLE),
        };
        if seen.contains(&fingerprint) {
            return fixed(StatusCode::CONFLICT);
        }
        if seen.len() >= MAX_DISTINCT_REQUESTS {
            return fixed(StatusCode::TOO_MANY_REQUESTS);
        }
        seen.insert(fingerprint);
    }
    let mut upstream = state
        .client
        .post(&state.upstream)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body);
    upstream = match state.route {
        ProviderRoute::AnthropicMessages => upstream
            .header("x-api-key", &state.secret)
            .header("anthropic-version", "2023-06-01"),
        ProviderRoute::OpenAiResponses => upstream.bearer_auth(&state.secret),
    };
    let response = match tokio::select! { _ = state.cancel.cancelled() => return fixed(StatusCode::SERVICE_UNAVAILABLE), r = upstream.send() => r }
    {
        Ok(r) => r,
        Err(_) => return fixed(StatusCode::BAD_GATEWAY),
    };
    let status = response.status();
    // Never reflect untrusted error bodies or arbitrary upstream headers.
    if !status.is_success() {
        return fixed(status);
    }
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| header::HeaderValue::from_static("application/octet-stream"));
    let cancel = state.cancel.clone();
    let incoming = Box::pin(response.bytes_stream());
    let stream = futures::stream::unfold(
        (0usize, incoming, permit, cancel),
        |(mut bytes, mut incoming, permit, cancel)| async move {
            let part = tokio::select! {
                _ = cancel.cancelled() => return None,
                part = incoming.next() => part?,
            };
            let result = part
                .map_err(|_| std::io::Error::other("provider response unavailable"))
                .and_then(|part| {
                    bytes = bytes
                        .checked_add(part.len())
                        .ok_or_else(|| std::io::Error::other("provider response too large"))?;
                    if bytes > MAX_RESPONSE {
                        return Err(std::io::Error::other("provider response too large"));
                    }
                    Ok(part)
                });
            Some((result, (bytes, incoming, permit, cancel)))
        },
    );
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from_stream(stream))
        .expect("provider response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;
    use tokio::sync::mpsc;

    async fn fixture(
        status: StatusCode,
        body: String,
    ) -> (
        String,
        mpsc::UnboundedReceiver<(HeaderMap, String)>,
        JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = mpsc::unbounded_channel();
        let app = Router::new().fallback(any(move |request: Request<Body>| {
            let sender = sender.clone();
            let body = body.clone();
            async move {
                let (parts, request_body) = request.into_parts();
                let bytes = to_bytes(request_body, MAX_REQUEST).await.unwrap();
                sender
                    .send((parts.headers, String::from_utf8(bytes.to_vec()).unwrap()))
                    .unwrap();
                Response::builder()
                    .status(status)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .header("x-sensitive-upstream", "hide-me")
                    .header(header::LOCATION, "/unexpected")
                    .body(Body::from(body))
                    .unwrap()
            }
        }));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}/v1/messages"), receiver, task)
    }
    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn fixed_route_capability_and_credential_custody() {
        for route in [
            ProviderRoute::AnthropicMessages,
            ProviderRoute::OpenAiResponses,
        ] {
            let (upstream, mut observed, server) =
                fixture(StatusCode::OK, "data: ok\n\n".into()).await;
            let credential = ProviderCredential::new(route, "real-provider-secret".into()).unwrap();
            let broker = ProviderBroker::start_inner(credential, upstream, false)
                .await
                .unwrap();
            let base = format!("http://{}", broker.address());
            let (path, name, dummy) = match route {
                ProviderRoute::AnthropicMessages => (
                    "/v1/messages",
                    "x-api-key",
                    broker.worker_capability().to_owned(),
                ),
                ProviderRoute::OpenAiResponses => (
                    "/v1/responses",
                    "authorization",
                    format!("Bearer {}", broker.worker_capability()),
                ),
            };
            let http = client();
            let denied = http
                .post(format!("{base}{path}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(name, "wrong")
                .body("{}")
                .send()
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
            let denied = http
                .post(format!("{base}{path}?target=evil"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(name, &dummy)
                .body("{}")
                .send()
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
            let denied = http
                .get(format!("{base}{path}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(name, &dummy)
                .send()
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
            let denied = http
                .post(format!("{base}/v1/other"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(name, &dummy)
                .body("{}")
                .send()
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
            assert!(observed.try_recv().is_err());
            let response = http
                .post(format!("{base}{path}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(name, &dummy)
                .header("x-attacker-header", "discard")
                .body("{}")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(response.headers().get("x-sensitive-upstream").is_none());
            assert_eq!(response.text().await.unwrap(), "data: ok\n\n");
            let repeat = http
                .post(format!("{base}{path}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(name, &dummy)
                .body("{}")
                .send()
                .await
                .unwrap();
            assert_eq!(repeat.status(), StatusCode::CONFLICT);
            let (headers, body) = observed.recv().await.unwrap();
            assert!(observed.try_recv().is_err());
            assert_eq!(body, "{}");
            assert!(headers.get("x-attacker-header").is_none());
            match route {
                ProviderRoute::AnthropicMessages => {
                    assert_eq!(headers["x-api-key"], "real-provider-secret")
                }
                ProviderRoute::OpenAiResponses => {
                    assert_eq!(headers["authorization"], "Bearer real-provider-secret")
                }
            }
            drop(broker);
            server.abort();
        }
    }

    #[tokio::test]
    async fn errors_and_redirects_are_not_reflected_or_followed() {
        let (upstream, mut observed, server) =
            fixture(StatusCode::TEMPORARY_REDIRECT, "SECRET_ECHO".into()).await;
        let broker = ProviderBroker::start_inner(
            ProviderCredential::new(ProviderRoute::OpenAiResponses, "real-secret".into()).unwrap(),
            upstream,
            false,
        )
        .await
        .unwrap();
        let response = client()
            .post(format!("http://{}/v1/responses", broker.address()))
            .header(header::CONTENT_TYPE, "application/json")
            .bearer_auth(broker.worker_capability())
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert!(!response.text().await.unwrap().contains("SECRET_ECHO"));
        assert!(observed.recv().await.is_some());
        assert!(observed.try_recv().is_err());
        drop(broker);
        server.abort();
    }

    #[tokio::test]
    async fn uncertain_upstream_delivery_cannot_repeat_identical_body() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 8192];
            let _ = socket.read(&mut buffer).await.unwrap();
            // Close after request bytes have arrived, before returning a receipt.
            drop(socket);
            tokio::time::timeout(Duration::from_millis(300), listener.accept())
                .await
                .is_err()
        });
        let broker = ProviderBroker::start_inner(
            ProviderCredential::new(ProviderRoute::OpenAiResponses, "real-secret".into()).unwrap(),
            format!("http://{address}/v1/responses"),
            false,
        )
        .await
        .unwrap();
        let url = format!("http://{}/v1/responses", broker.address());
        let http = client();
        let first = http
            .post(&url)
            .header(header::CONTENT_TYPE, "application/json")
            .bearer_auth(broker.worker_capability())
            .body("{\"work\":1}")
            .send()
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::BAD_GATEWAY);
        let second = http
            .post(&url)
            .header(header::CONTENT_TYPE, "application/json")
            .bearer_auth(broker.worker_capability())
            .body("{\"work\":1}")
            .send()
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::CONFLICT);
        assert!(
            server.await.unwrap(),
            "uncertain request was delivered again"
        );
    }

    #[tokio::test]
    async fn request_response_and_ipv6_reservations_are_bounded() {
        let (upstream, mut observed, server) =
            fixture(StatusCode::OK, "x".repeat(MAX_RESPONSE + 1)).await;
        let broker = ProviderBroker::start_inner(
            ProviderCredential::new(ProviderRoute::OpenAiResponses, "real-secret".into()).unwrap(),
            upstream,
            false,
        )
        .await
        .unwrap();
        assert!(
            tokio::net::TcpListener::bind((Ipv6Addr::LOCALHOST, broker.address().port()))
                .await
                .is_err()
        );
        let url = format!("http://{}/v1/responses", broker.address());
        let http = client();
        let response = http
            .post(&url)
            .header(header::CONTENT_TYPE, "application/json")
            .bearer_auth(broker.worker_capability())
            .body("x".repeat(MAX_REQUEST + 1))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(observed.try_recv().is_err());
        let response = http
            .post(&url)
            .header(header::CONTENT_TYPE, "application/json")
            .bearer_auth(broker.worker_capability())
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.bytes().await.is_err(),
            "oversized response stream must abort"
        );
        assert!(observed.recv().await.is_some());
        drop(broker);
        server.abort();
    }

    #[tokio::test]
    async fn dropping_broker_cancels_a_stalled_response() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().fallback(any(|| async {
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(futures::stream::pending::<
                    Result<axum::body::Bytes, std::io::Error>,
                >()))
                .unwrap()
        }));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let broker = ProviderBroker::start_inner(
            ProviderCredential::new(ProviderRoute::OpenAiResponses, "real-secret".into()).unwrap(),
            format!("http://{address}/v1/responses"),
            false,
        )
        .await
        .unwrap();
        let response = tokio::time::timeout(
            Duration::from_secs(2),
            client()
                .post(format!("http://{}/v1/responses", broker.address()))
                .header(header::CONTENT_TYPE, "application/json")
                .bearer_auth(broker.worker_capability())
                .body("{}")
                .send(),
        )
        .await
        .unwrap()
        .unwrap();
        drop(broker);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), response.bytes())
                .await
                .is_ok()
        );
        server.abort();
    }

    #[tokio::test]
    async fn public_start_fails_closed_without_full_loopback_exclusivity() {
        let credential =
            ProviderCredential::new(ProviderRoute::OpenAiResponses, "real-secret".into()).unwrap();
        assert!(ProviderBroker::start(credential).await.is_err());
    }

    #[test]
    fn secret_rejects_invalid_header_values() {
        assert!(ProviderCredential::new(ProviderRoute::OpenAiResponses, "".into()).is_err());
        assert!(ProviderCredential::new(ProviderRoute::OpenAiResponses, "a\nb".into()).is_err());
        assert!(ProviderCredential::new(ProviderRoute::OpenAiResponses, "x".repeat(8193)).is_err());
    }
}
