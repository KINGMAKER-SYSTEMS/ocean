//! `POST /v1/hub/model-stream`: relay one model stream through this daemon's
//! own provider login (login hub part 2, issue #970; the client is
//! `ocean-protocol`'s `HubProvider`). The hub resolves the credential for
//! `request.provider` itself — the caller never supplies one — after the same
//! OAuth refresh seam ordinary turns run. Events return as
//! `application/x-ndjson`, one JSON event per line, each flushed as produced,
//! and a client disconnect cancels the upstream call. Nothing here logs the
//! request context or a credential.

use axum::body::Body;
use axum::extract::{rejection::JsonRejection, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use ocean_core::usage::{Asker, Purpose};
use ocean_protocol::pictures::HUB_PICTURE_BYTES;
use ocean_protocol::providers::hub::{HubRefusal, HubStreamRequest};
use ocean_protocol::retry::{retry_config, RetryConfig};
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AuthMethod, Context, Error, FailureClass, Meter,
    MeterSink, Model, StopReason, StreamOptions, Usage,
};
use ocean_providers::{ProviderEnv, ProviderId, ResolvedCredential, PRIMARY_ACCOUNT};
use serde_json::json;
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;

use crate::room_operator::{OperatorAuthError, OPERATOR_HEADER};
use crate::AppState;

/// Room for the pictures of a request and for its text. A long turn can fill a
/// window of 1,000,000 tokens, which is up to 4 MB of JSON. Axum's default is 2 MiB.
pub(crate) const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
const _: () = assert!(MAX_BODY_BYTES > HUB_PICTURE_BYTES + 5_000_000);

#[cfg(test)]
pub(crate) const HUB_STREAM_PATH: &str = "/v1/hub/model-stream";

/// Every `ProviderId` a hub request may name, by wire name.
const WIRE_PROVIDERS: [ProviderId; 20] = [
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
    ProviderId::Grok,
    ProviderId::Cursor,
    ProviderId::Antigravity,
    ProviderId::OpenAiCompatible,
    ProviderId::Ollama,
    ProviderId::LlamaCpp,
    ProviderId::Mesh,
    ProviderId::Fake,
];

fn provider_from_wire(name: &str) -> Option<ProviderId> {
    WIRE_PROVIDERS
        .into_iter()
        .find(|provider| provider.as_str() == name)
}

/// Fixed-shape refusal: a code and the requested provider, never a
/// credential or request detail.
fn refuse(status: StatusCode, code: &str, provider: &str) -> Response {
    (status, Json(json!({ "error": code, "provider": provider }))).into_response()
}

fn not_ready(provider: &str) -> Response {
    refuse(StatusCode::CONFLICT, "hub_provider_not_ready", provider)
}

/// The hub client presents the operator key as `Authorization: Bearer`; the
/// surfaces present it as `x-ocean-operator`. One credential, one check: the
/// bearer form is normalized onto the header the existing
/// [`crate::room_operator::OperatorIdentity::authorize`] reads, so cookie
/// refusal, the origin check and the constant-time compare are unchanged.
fn operator_headers(headers: &HeaderMap) -> HeaderMap {
    let mut normalized = headers.clone();
    if normalized.contains_key(OPERATOR_HEADER) {
        return normalized;
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .and_then(|token| HeaderValue::from_str(token).ok());
    if let Some(bearer) = bearer {
        normalized.insert(OPERATOR_HEADER, bearer);
    }
    normalized
}

/// This route speaks bearer auth, so an operator refusal is 401 — except an
/// unconfigured operator key, which stays the daemon-wide 503.
fn operator_refusal(error: OperatorAuthError) -> Response {
    let status = if matches!(error, OperatorAuthError::Unavailable) {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::UNAUTHORIZED
    };
    (status, Json(json!({ "error": error.code() }))).into_response()
}

/// Shape refusals that need no credential. A native CLI login is owned by the
/// vendor CLI, so the hub has nothing to relay; `ocean-hub` would chain one
/// relay into another.
fn shape_refusal(provider: &str, api: &str) -> Option<Response> {
    let unprocessable = |code: &str| refuse(StatusCode::UNPROCESSABLE_ENTITY, code, provider);
    if api == "ocean-hub" {
        return Some(unprocessable("hub_api_relay_chain"));
    }
    // A native CLI login is owned by the vendor CLI: nothing to relay.
    if matches!(provider, "grok" | "cursor" | "antigravity" | "openai-codex") {
        return Some(unprocessable("hub_provider_native_cli"));
    }
    if api == "native-cli" {
        return Some(unprocessable("hub_api_native_cli"));
    }
    provider_from_wire(provider)
        .is_none()
        .then(|| unprocessable("hub_provider_unknown"))
}

/// The hub's own credential for `provider`, against the daemon's provider
/// environment and through the chain `resolve_credential_from_env` runs. `Ok`
/// with `None` means a keyless local provider (Ollama, llama.cpp, mesh) that is
/// ready without a credential; a credentialed provider with no login is 409.
async fn hub_credential(
    env: ProviderEnv,
    provider: ProviderId,
) -> Result<Option<ResolvedCredential>, Response> {
    let name = provider.as_str();
    let requires_credential = provider.requires_credential();
    ocean_agent::ensure_login_fresh(&env, &provider).await;
    // Auth-file and keychain reads are blocking I/O.
    let resolved = tokio::task::spawn_blocking(move || {
        ocean_providers::resolve_credential_for_env(&env, &provider)
    })
    .await;
    match resolved {
        Ok(Ok(Some(credential))) => Ok(Some(credential)),
        Ok(Ok(None)) if !requires_credential => Ok(None),
        _ => Err(not_ready(name)),
    }
}

/// `POST /v1/hub/model-stream`.
pub(crate) async fn model_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<HubStreamRequest>, JsonRejection>,
) -> Response {
    // Same operator credential as every other `/v1` operator route; an
    // unauthenticated request is refused before anything is resolved.
    if let Err(error) = state.room_operator.authorize(&operator_headers(&headers)) {
        return operator_refusal(error);
    }
    let Ok(Json(request)) = payload else {
        return refuse(StatusCode::BAD_REQUEST, "invalid_request", "");
    };
    if let Some(response) = shape_refusal(&request.provider, &request.api) {
        return response;
    }
    let provider = provider_from_wire(&request.provider).expect("shape checked above");
    let env = state.provider_logins.models_provider_env();
    let credential = match hub_credential(env, provider.clone()).await {
        Ok(credential) => credential,
        Err(response) => return response,
    };
    let sink = state.runtime.meter_sink();
    let meter = sink.map(|sink| relay_meter(sink, &provider, &request, credential.as_ref()));
    stream_response(request, credential, meter, state.shutdown.child_token()).await
}

/// The other Ocean keeps its own row, and this one shows what its logins gave away.
fn relay_meter(
    sink: &MeterSink,
    provider: &ProviderId,
    request: &HubStreamRequest,
    credential: Option<&ResolvedCredential>,
) -> Meter {
    Meter {
        sink: sink.clone(),
        asker: Asker {
            session: request.options.session_id.clone(),
            ..Asker::new(Purpose::Relay)
        },
        login: ocean_providers::login(provider, &request.base_url, credential, PRIMARY_ACCOUNT),
    }
}

async fn stream_response(
    request: HubStreamRequest,
    credential: Option<ResolvedCredential>,
    meter: Option<Meter>,
    cancel: CancellationToken,
) -> Response {
    let provider_name = request.provider.clone();
    let model = Model {
        api: request.api,
        supports_images: request.supports_images,
        ..Model::openai_compat(
            request.provider,
            request.model_id,
            request.base_url,
            request.context_window,
            request.max_tokens,
        )
    };
    let context = Context {
        system_prompt: request.context.system_prompt,
        messages: request.context.messages,
        tools: request.context.tools,
        dynamic_tool_declarations: request.context.dynamic_tool_declarations,
        tool_choice: request.context.tool_choice,
    };
    let options = StreamOptions {
        // Auth always comes from the hub's credential, never from the caller.
        api_key: credential
            .as_ref()
            .map(|credential| credential.secret.expose().to_owned()),
        auth: AuthMethod::of(credential.as_ref()),
        temperature: request.options.temperature,
        max_tokens: request.options.max_tokens,
        reasoning: request.options.reasoning,
        session_id: request.options.session_id,
        retry_config: request.options.max_attempts.map(|attempts| {
            let own = retry_config();
            RetryConfig {
                max_attempts: attempts.clamp(1, own.max_attempts),
                ..own.clone()
            }
        }),
        meter,
        cancel: Some(cancel.clone()),
        ..StreamOptions::default()
    };
    let stream = match ocean_protocol::stream_simple(&model, &context, &options).await {
        Ok(stream) => stream,
        Err(error) => return upstream_refusal(&error, &provider_name),
    };
    let tag = (model.provider.clone(), model.id.clone(), model.api.clone());
    // Owned by the body stream: a client disconnect drops the body, which
    // drops this guard and cancels the token every provider stream selects
    // on, aborting the upstream request.
    let abort_on_drop = cancel.drop_guard();
    let body = Body::from_stream(stream.map(move |event| {
        let _guard = &abort_on_drop;
        wire_line(event, &tag)
    }));
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        body,
    )
        .into_response()
}

/// One ndjson line per event. A reply that the provider or this hub's shutdown
/// cuts off is cut off for the client too, which then sends the round again. Any
/// other failure becomes the terminal `error` event providers emit themselves.
fn wire_line(
    event: Result<AssistantMessageEvent, Error>,
    tag: &(String, String, String),
) -> Result<Vec<u8>, std::io::Error> {
    let event = match event {
        Ok(event) => event,
        Err(error) => {
            let error_message = match error.failure().class {
                FailureClass::Interrupted | FailureClass::Unreachable | FailureClass::Cancelled => {
                    return Err(std::io::Error::other(error))
                }
                // Not a refusal: only the text says what is wrong.
                FailureClass::Other => error.to_string(),
                _ => serde_json::to_string(&HubRefusal::new(&tag.0, &error))?,
            };
            AssistantMessageEvent::Error {
                reason: StopReason::Error,
                error: AssistantMessage {
                    content: Vec::new(),
                    api: tag.2.clone(),
                    provider: tag.0.clone(),
                    model: tag.1.clone(),
                    usage: Usage::default(),
                    stop_reason: StopReason::Error,
                    error_message: Some(error_message),
                    timestamp: ocean_protocol::now_ms(),
                },
            }
        }
    };
    let mut line = serde_json::to_vec(&event)?;
    line.push(b'\n');
    Ok(line)
}

fn upstream_refusal(error: &Error, provider: &str) -> Response {
    match error {
        Error::UnsupportedProvider(_) => refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "hub_api_unsupported",
            provider,
        ),
        // Only this hub's shutdown cancels a call before the reply opens. The
        // client reads a 503 as an overload, so it asks again.
        Error::Cancelled => refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "hub_shutting_down",
            provider,
        ),
        // Ocean's own words, which the client's turn reads as a busy local model.
        Error::ProviderError { body, .. } if error.is_local_unavailable() => {
            (StatusCode::SERVICE_UNAVAILABLE, body.clone()).into_response()
        }
        _ => (
            StatusCode::BAD_GATEWAY,
            Json(HubRefusal::new(provider, error)),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use ocean_protocol::Message;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::oneshot;
    use tower::ServiceExt;

    const KEY: &str = "test-hub-operator";
    const DEEPSEEK_AUTH: &str = r#"{"deepseek":{"api_key":"hub-deepseek-key"}}"#;
    const FIRST_EVENT: &str = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"},",
        "\"finish_reason\":null}]}\n\n"
    );
    const SECOND_EVENT: &str = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"},",
        "\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
    );

    /// The real router with a pinned operator key and auth file. The auth
    /// file is what `resolve_credential_for_env` reads: with `None` the hub
    /// holds no credential at all.
    fn app(auth_json: Option<&str>) -> axum::Router {
        app_until(CancellationToken::new(), auth_json)
    }

    /// The same, until `shutdown`.
    fn app_until(shutdown: CancellationToken, auth_json: Option<&str>) -> axum::Router {
        router(state_until(shutdown, auth_json))
    }

    fn router(state: AppState) -> axum::Router {
        crate::app_router(Default::default(), Default::default(), true).with_state(state)
    }

    fn state_until(shutdown: CancellationToken, auth_json: Option<&str>) -> AppState {
        // The fixture must outlive the request it serves: leak the directory.
        let dir = Box::leak(Box::new(tempfile::tempdir().unwrap()));
        let dir: &tempfile::TempDir = dir;
        let auth_file = dir.path().join("auth.json");
        if let Some(body) = auth_json {
            std::fs::write(&auth_file, body).unwrap();
        }
        AppState {
            room_operator: Arc::new(crate::room_operator::OperatorIdentity::for_test(
                Some(KEY),
                vec!["http://127.0.0.1:8790".into()],
            )),
            provider_logins: Arc::new(crate::provider_auth::ProviderLogins::with_auth_file(
                auth_file,
            )),
            shutdown,
            ..crate::tests::fake_convene_state(dir)
        }
    }

    fn payload(provider: &str, api: &str, base_url: &str) -> Value {
        let model = Model {
            api: api.into(),
            ..Model::openai_compat(provider, "hub-model", base_url, 8_192, 1_024)
        };
        let context = Context {
            messages: vec![Message::user_text("hello")],
            ..Context::default()
        };
        serde_json::to_value(HubStreamRequest::new(
            &model,
            &context,
            &StreamOptions::default(),
        ))
        .unwrap()
    }

    fn request(key: Option<&str>, bearer: bool, body: &Value) -> Request<Body> {
        let mut request = Request::post(HUB_STREAM_PATH)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        match (key, bearer) {
            (Some(key), false) => {
                request
                    .headers_mut()
                    .insert(OPERATOR_HEADER, key.parse().unwrap());
            }
            (Some(key), true) => {
                request.headers_mut().insert(
                    header::AUTHORIZATION,
                    format!("Bearer {key}").parse().unwrap(),
                );
            }
            _ => {}
        }
        request
    }

    async fn send(
        app: axum::Router,
        key: Option<&str>,
        bearer: bool,
        body: &Value,
    ) -> (StatusCode, HeaderMap, String) {
        let response = app.oneshot(request(key, bearer, body)).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        (
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    /// Loopback OpenAI-compatible stub. Reads the whole request, reports the
    /// `Authorization` header it saw, then answers `body`. With `hold`, it
    /// advertises the full body but sends only [`FIRST_EVENT`] and reports
    /// whether the relay closed the connection.
    async fn stub(body: impl Into<String>, hold: bool) -> Stub {
        let body = body.into();
        let body: &'static str = Box::leak(body.into_boxed_str());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (authorization_tx, authorization) = oneshot::channel();
        let (closed_tx, closed) = oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let head = loop {
                let mut buffer = [0u8; 4096];
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0, "request ended before headers");
                raw.extend_from_slice(&buffer[..count]);
                if let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
                    let length = head
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if raw.len() >= end + 4 + length {
                        break head;
                    }
                }
            };
            let authorization = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("authorization")
                        .then(|| value.trim().to_owned())
                })
                .filter(|value| !value.is_empty());
            let _ = authorization_tx.send(authorization);
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            if hold {
                socket.write_all(FIRST_EVENT.as_bytes()).await.unwrap();
                let mut byte = [0u8; 1];
                let closed = matches!(
                    tokio::time::timeout(Duration::from_secs(5), socket.read(&mut byte)).await,
                    Ok(Ok(0)) | Ok(Err(_))
                );
                let _ = closed_tx.send(closed);
                return;
            }
            socket.write_all(body.as_bytes()).await.unwrap();
            let _ = closed_tx.send(false);
        });
        Stub {
            origin,
            authorization,
            closed,
        }
    }

    struct Stub {
        origin: String,
        authorization: oneshot::Receiver<Option<String>>,
        closed: oneshot::Receiver<bool>,
    }

    #[tokio::test]
    async fn hub_stream_refuses_an_unauthenticated_request_with_401() {
        let app = app(Some(DEEPSEEK_AUTH));
        let body = payload("deepseek", "openai-completions", "http://127.0.0.1:9");
        let (status, _, text) = send(app.clone(), None, false, &body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(text, r#"{"error":"operator_credential_missing"}"#);
        let (status, _, text) = send(app, Some("wrong-key"), true, &body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(text, r#"{"error":"operator_credential_invalid"}"#);
    }

    #[tokio::test]
    async fn hub_stream_refuses_a_provider_without_a_hub_credential_with_409() {
        let app = app(None);
        let (status, _, text) = send(
            app,
            Some(KEY),
            false,
            &payload("deepseek", "openai-completions", "http://127.0.0.1:9"),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            text,
            r#"{"error":"hub_provider_not_ready","provider":"deepseek"}"#
        );
    }

    #[tokio::test]
    async fn hub_stream_refuses_native_cli_and_relay_chains_with_422() {
        for (provider, api, code) in [
            ("grok", "native-cli", "hub_provider_native_cli"),
            ("cursor", "native-cli", "hub_provider_native_cli"),
            ("antigravity", "native-cli", "hub_provider_native_cli"),
            ("openai-codex", "codex-responses", "hub_provider_native_cli"),
            ("deepseek", "ocean-hub", "hub_api_relay_chain"),
            ("deepseek", "native-cli", "hub_api_native_cli"),
            (
                "no-such-provider",
                "openai-completions",
                "hub_provider_unknown",
            ),
        ] {
            let (status, _, text) = send(
                app(Some(DEEPSEEK_AUTH)),
                Some(KEY),
                true,
                &payload(provider, api, "http://127.0.0.1:9"),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{provider}");
            assert_eq!(
                text,
                format!(r#"{{"error":"{code}","provider":"{provider}"}}"#)
            );
        }
    }

    #[tokio::test]
    async fn hub_stream_relays_ndjson_with_the_hubs_credential() {
        let upstream = stub(&format!("{FIRST_EVENT}{SECOND_EVENT}"), false).await;
        let mut body = payload("deepseek", "openai-completions", &upstream.origin);
        // The caller has no api_key field to use; anything it sends there is
        // ignored, and only the hub's credential reaches the provider.
        body["options"]["api_key"] = json!("caller-chosen-key");
        let (status, headers, text) = send(app(Some(DEEPSEEK_AUTH)), Some(KEY), true, &body).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "application/x-ndjson");
        let events: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("one JSON event per line"))
            .collect();
        assert!(events.len() >= 3, "{text}");
        assert_eq!(events[0]["type"], "start");
        let streamed: String = events
            .iter()
            .filter(|event| event["type"] == "text_delta")
            .filter_map(|event| event["delta"].as_str())
            .collect();
        assert_eq!(streamed, "Hello");
        assert_eq!(events.last().unwrap()["type"], "done");
        assert_eq!(
            upstream.authorization.await.unwrap().as_deref(),
            Some("Bearer hub-deepseek-key")
        );
    }

    #[tokio::test]
    async fn a_relayed_request_leaves_a_row_with_the_hubs_login() {
        let upstream = stub(&format!("{FIRST_EVENT}{SECOND_EVENT}"), false).await;
        let mut body = payload("deepseek", "openai-completions", &upstream.origin);
        body["options"]["session_id"] = json!("a chat over there");
        let rows = Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = rows.clone();
        let sink = MeterSink::new(move |row| kept.lock().unwrap().push(row));
        let mut state = state_until(CancellationToken::new(), Some(DEEPSEEK_AUTH));
        state.runtime = Arc::new((*state.runtime).clone().with_meter(sink));
        let (status, _, _) = send(router(state), Some(KEY), true, &body).await;
        assert_eq!(status, StatusCode::OK);
        let rows = rows.lock().unwrap();
        let [row] = &rows[..] else {
            panic!("one row: {rows:?}");
        };
        assert_eq!(row.asker.purpose, Purpose::Relay);
        assert_eq!(row.asker.session.as_deref(), Some("a chat over there"));
        assert_eq!(row.login.provider, "deepseek");
        assert_eq!(row.login.label.as_deref(), Some(PRIMARY_ACCOUNT));
        assert_eq!(row.failure, None);
        assert!(!format!("{row:?}").contains("hub-deepseek-key"));
    }

    /// Axum's default limit is 2 MiB. A chat that fills a 1,000,000-token
    /// window is larger, for example when DeepSeek gets its reasoning back.
    #[tokio::test]
    async fn hub_stream_accepts_a_chat_that_fills_a_large_context_window() {
        let upstream = stub(format!("{FIRST_EVENT}{SECOND_EVENT}"), false).await;
        let mut body = payload("deepseek", "openai-completions", &upstream.origin);
        body["context"]["messages"] = json!([
            Message::user_text("x".repeat(4_000_000)),
            Message::user_text("hello"),
        ]);
        let (status, _, text) = send(app(Some(DEEPSEEK_AUTH)), Some(KEY), true, &body).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(text.contains(r#""type":"done""#), "{text}");
    }

    #[tokio::test]
    async fn hub_stream_aborts_the_upstream_call_when_the_client_disconnects() {
        let upstream = stub(&format!("{FIRST_EVENT}{SECOND_EVENT}"), true).await;
        let response = app(Some(DEEPSEEK_AUTH))
            .oneshot(request(
                Some(KEY),
                false,
                &payload("deepseek", "openai-completions", &upstream.origin),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        // Dropping the body is what a client disconnect does.
        drop(response.into_body());
        assert!(
            upstream.closed.await.unwrap(),
            "the relay left the upstream request running after the client left"
        );
    }

    /// A client behind the hub learns whether to wait, how long and whether the
    /// hub has already tried again, but not what the provider wrote.
    #[tokio::test]
    async fn hub_stream_says_what_the_providers_refusal_means() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let secs = Duration::from_secs;
        for (status, headers, body, max_attempts, class, resets_in, wait_helps, given_up) in [
            (
                429,
                vec![],
                r#"{"error":{"code":"usage_limit_reached","message":"PROVIDER TEXT","resets_in_seconds":7200}}"#,
                None,
                FailureClass::QuotaSpent,
                Some(secs(7200)),
                false,
                false,
            ),
            (
                401,
                vec![],
                "PROVIDER TEXT",
                None,
                FailureClass::LoginRejected,
                None,
                false,
                false,
            ),
            (
                429,
                vec![("retry-after", "100")],
                "PROVIDER TEXT",
                None,
                FailureClass::RateLimited,
                Some(secs(100)),
                true,
                true,
            ),
            (
                503,
                vec![("x-should-retry", "false")],
                "PROVIDER TEXT",
                None,
                FailureClass::Overloaded,
                None,
                false,
                true,
            ),
            // The turn asks for one request after a long wait.
            (
                503,
                vec![],
                "PROVIDER TEXT",
                Some(1),
                FailureClass::Overloaded,
                None,
                true,
                true,
            ),
        ] {
            let calls = Arc::new(AtomicUsize::new(0));
            let seen = calls.clone();
            let upstream = serve(axum::Router::new().fallback(move || {
                seen.fetch_add(1, Ordering::SeqCst);
                let mut response = (StatusCode::from_u16(status).unwrap(), body).into_response();
                for (name, value) in &headers {
                    response.headers_mut().insert(*name, value.parse().unwrap());
                }
                std::future::ready(response)
            }))
            .await;
            let hub = serve(app(Some(DEEPSEEK_AUTH))).await;
            let error = ask(hub, upstream, max_attempts)
                .await
                .err()
                .expect("the provider refuses");
            let failure = error.failure();
            assert_eq!(
                (failure.class, failure.resets_in, failure.wait_helps),
                (class, resets_in, wait_helps),
                "{error}"
            );
            assert_eq!(
                matches!(error, Error::RetryExhausted { .. }),
                given_up,
                "{error}"
            );
            assert_eq!(error.http_status(), Some(502), "{error}");
            assert!(!error.to_string().contains("PROVIDER TEXT"), "{error}");
            assert_eq!(calls.load(Ordering::SeqCst), 1, "{error}");
        }
    }

    /// A hub that restarts is back in a moment, so its client asks again.
    #[tokio::test]
    async fn a_hub_that_shuts_down_between_attempts_looks_overloaded() {
        let shutdown = CancellationToken::new();
        let stop = shutdown.clone();
        let upstream = serve(axum::Router::new().fallback(move || {
            stop.cancel();
            std::future::ready((StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "30")]))
        }))
        .await;
        let hub = serve(app_until(shutdown, Some(DEEPSEEK_AUTH))).await;
        let asked = tokio::time::timeout(Duration::from_secs(10), ask(hub, upstream, None));
        let error = asked
            .await
            .expect("the shutdown ends the wait")
            .err()
            .expect("the hub gives no reply");
        let failure = error.failure();
        assert_eq!(
            (failure.class, failure.wait_helps),
            (FailureClass::Overloaded, true),
            "{error}"
        );
        assert!(!matches!(error, Error::RetryExhausted { .. }), "{error}");
    }

    /// The round retry decides by the error that ends a reply, so it must mean
    /// the same as without the hub.
    #[tokio::test]
    async fn a_reply_that_fails_behind_the_hub_fails_the_same_way_for_its_client() {
        /// `rest`: what the provider sends once its first words have arrived.
        async fn last_error(shut_down: bool, rest: std::io::Result<&'static [u8]>) -> Error {
            let shutdown = CancellationToken::new();
            let arrived = CancellationToken::new();
            let seen = arrived.clone();
            let rest = Arc::new(std::sync::Mutex::new(Some(rest)));
            let upstream = serve(axum::Router::new().fallback(move || {
                let (arrived, rest) = (arrived.clone(), rest.clone());
                let rest = futures::stream::once(async move {
                    arrived.cancelled().await;
                    rest.lock().unwrap().take().expect("one request")
                });
                let first = tokio_stream::once(Ok(FIRST_EVENT.as_bytes()));
                std::future::ready(Body::from_stream(first.chain(rest)))
            }))
            .await;
            let hub = serve(app_until(shutdown.clone(), Some(DEEPSEEK_AUTH))).await;
            let mut reply = ask(hub, upstream, None).await.expect("the reply opens");
            loop {
                let next = tokio::time::timeout(Duration::from_secs(10), reply.next()).await;
                match next.expect("the reply ends").expect("with an error") {
                    Ok(AssistantMessageEvent::TextDelta { .. }) => {
                        if shut_down {
                            shutdown.cancel();
                        }
                        seen.cancel();
                    }
                    Ok(AssistantMessageEvent::Error { error, .. }) => {
                        return Error::InvalidResponse(error.error_message.unwrap())
                    }
                    Ok(_) => {}
                    Err(error) => return error,
                }
            }
        }

        let cut = Err(std::io::Error::other("cut"));
        for (shut_down, rest) in [(false, cut), (true, Ok(SECOND_EVENT.as_bytes()))] {
            let error = last_error(shut_down, rest).await;
            assert!(
                matches!(&error, Error::Http(error) if !error.is_request()),
                "shut_down {shut_down}: {error:?}"
            );
        }
        let limit = br#"data: {"error":{"code":"rate_limit_exceeded","message":"PROVIDER TEXT, try again in 20s"}}

"#;
        let error = last_error(false, Ok(limit)).await;
        let failure = error.failure();
        assert_eq!(
            (failure.class, failure.resets_in, failure.wait_helps),
            (
                FailureClass::RateLimited,
                Some(Duration::from_secs(20)),
                true
            ),
            "{error}"
        );
        assert!(!error.to_string().contains("PROVIDER TEXT"), "{error}");
        let error = last_error(false, Ok(b"data: \xff\n\n")).await;
        assert!(
            matches!(&error, Error::InvalidResponse(text) if text.contains("sse: ")),
            "{error:?}"
        );
    }

    /// One request through `hub` to the provider at `upstream`, as a turn on
    /// another host sends it.
    async fn ask(
        hub: String,
        upstream: String,
        max_attempts: Option<u32>,
    ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
        use ocean_protocol::{providers::hub::HubProvider, Provider};

        let model = Model {
            api: "ocean-hub".into(),
            provider: "deepseek".into(),
            base_url: hub,
            ..Model::openai_gpt_4o_mini()
        };
        let options = StreamOptions {
            api_key: Some(KEY.into()),
            base_url: Some(upstream),
            hub_upstream_api: Some("openai-completions".into()),
            retry_config: max_attempts.map(|max_attempts| RetryConfig {
                max_attempts,
                ..RetryConfig::default()
            }),
            ..StreamOptions::default()
        };
        HubProvider::new()
            .stream(&model, &Context::default(), &options)
            .await
    }

    async fn serve(router: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        origin
    }

    #[tokio::test]
    async fn a_busy_local_model_stays_one_behind_the_hub() {
        let busy = |status, body: String| Error::ProviderError { status, body };
        let text = format!("{}m is busy", ocean_protocol::error::LOCAL_UNAVAILABLE);
        let response = upstream_refusal(&busy(503, text), "ollama");
        let status = response.status().as_u16();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let received = busy(status, String::from_utf8(body.to_vec()).unwrap());
        assert!(received.is_local_unavailable(), "{received}");
    }

    #[test]
    fn provider_from_wire_resolves_known_and_rejects_unknown_names() {
        for provider in WIRE_PROVIDERS {
            assert_eq!(
                provider_from_wire(provider.as_str()),
                Some(provider.clone()),
                "wire provider {:?} must round-trip",
                provider.as_str()
            );
        }
        for (wire, expected) in [
            ("deepseek", ProviderId::DeepSeek),
            ("openai", ProviderId::OpenAi),
            ("openai-codex", ProviderId::OpenAiCodex),
            ("openai-chatgpt", ProviderId::OpenAiChatGpt),
            ("anthropic", ProviderId::Anthropic),
            ("claude-code", ProviderId::ClaudeCode),
            ("grok", ProviderId::Grok),
            ("cursor", ProviderId::Cursor),
            ("antigravity", ProviderId::Antigravity),
        ] {
            assert_eq!(provider_from_wire(wire), Some(expected), "wire={wire:?}");
        }
        for unknown in [
            "",
            "no-such-provider",
            "DeepSeek",
            " deepseek ",
            "ocean-hub",
            "native-cli",
        ] {
            assert_eq!(provider_from_wire(unknown), None, "unknown={unknown:?}");
        }
    }
}
