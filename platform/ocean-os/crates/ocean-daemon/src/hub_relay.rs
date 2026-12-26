//! `POST /v1/hub/model-stream`: the login hub. It sends one model request of another
//! Ocean with a login of this one (the client is `ocean-protocol`'s `HubProvider`).
//!
//! The request names a provider and a model. Where it goes, over which protocol and
//! with which login is decided here, as for a turn of this Ocean
//! ([`ocean_providers::lent_selection`], [`ocean_agent::lend`]). Another machine needs a
//! key that `ocean hub key new` made and that opens this route alone; the operator key
//! counts only on this computer.
//!
//! Events return as `application/x-ndjson`, one JSON event per line, each flushed as
//! produced, and a client disconnect cancels the upstream call. Nothing here logs the
//! request context or a credential.

use axum::body::Body;
use axum::extract::{FromRequest as _, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use ocean_core::usage::{Asker, Purpose};
use ocean_protocol::pictures::HUB_PICTURE_BYTES;
use ocean_protocol::providers::hub::{HubRefusal, HubStreamRequest};
use ocean_protocol::retry::{retry_config, RetryConfig};
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, Context, Error, FailureClass, Meter, MeterSink, Model,
    StopReason, StreamOptions, Usage,
};
use ocean_providers::{lent_selection, HubKeys, ModelSelection, PRIMARY_ACCOUNT};
use serde_json::json;
use tokio_stream::StreamExt;

use crate::host_guard::asked_on_this_computer;
use crate::room_operator::OPERATOR_HEADER;
use crate::AppState;

/// Room for the pictures of a request and for its text. A long turn can fill a
/// window of 1,000,000 tokens, which is up to 4 MB of JSON. Axum's default is 2 MiB.
pub(crate) const MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
const _: () = assert!(MAX_BODY_BYTES > HUB_PICTURE_BYTES + 5_000_000);

#[cfg(test)]
pub(crate) const HUB_STREAM_PATH: &str = "/v1/hub/model-stream";

/// A borrowing Ocean of any age shows this text to its person.
const KEY_REQUIRED: &str = "this login hub does not know the key. On the hub, run \
    `ocean hub key new <name>`; here, set OCEAN_LOGIN_HUB_KEY to the key that it prints \
    and restart Ocean. The hub's operator key works only on the hub itself.";

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let key = value.strip_prefix("Bearer ")?.trim();
    (!key.is_empty()).then_some(key)
}

/// Whether the caller has a hub key, or on this computer the operator key: as
/// `Authorization: Bearer`, or in the header that every other operator route reads.
fn admitted(state: &AppState, request: &Request) -> bool {
    let key = bearer(request.headers());
    let keys = HubKeys::in_config_dir(state.runtime.config_dir());
    match key.map(|key| keys.accept(key)) {
        Some(Ok(true)) => return true,
        Some(Err(error)) => tracing::warn!(%error, "no hub key works"),
        _ => {}
    }
    if !asked_on_this_computer(request) {
        return false;
    }
    let mut headers = request.headers().clone();
    if let Some(key) = key.and_then(|key| HeaderValue::from_str(key).ok()) {
        headers.entry(OPERATOR_HEADER).or_insert(key);
    }
    state.room_operator.authorize(&headers).is_ok()
}

fn unserved(status: StatusCode, provider: &str, class: FailureClass, message: String) -> Response {
    let refusal = HubRefusal::unserved(provider, class, message);
    (status, Json(refusal)).into_response()
}

/// A request over the limit is read to its end as well, in vain: a client that still sends
/// when the connection closes never sees the answer.
async fn read_request(request: Request) -> Result<HubStreamRequest, Response> {
    let invalid = || {
        let body = json!({ "error": "invalid_request" });
        (StatusCode::BAD_REQUEST, Json(body)).into_response()
    };
    let (head, body) = request.into_parts();
    let mut chunks = body.into_data_stream();
    let (mut bytes, mut size) = (Vec::new(), 0);
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| invalid())?;
        size += chunk.len();
        if size <= MAX_BODY_BYTES {
            bytes.extend_from_slice(&chunk);
        } else if size > 10 * MAX_BODY_BYTES {
            break;
        }
    }
    if size > MAX_BODY_BYTES {
        return Err(unserved(
            StatusCode::PAYLOAD_TOO_LARGE,
            "ocean-hub",
            FailureClass::BadRequest,
            format!(
                "this chat is too large for the login hub, which takes {} MB at once. Compact it \
                 or start a new one.",
                MAX_BODY_BYTES / 1_000_000
            ),
        ));
    }
    let request = Request::from_parts(head, Body::from(bytes));
    let read = Json::<HubStreamRequest>::from_request(request, &()).await;
    read.map(|Json(request)| request).map_err(|_| invalid())
}

/// `POST /v1/hub/model-stream`.
pub(crate) async fn model_stream(State(state): State<AppState>, request: Request) -> Response {
    if !admitted(&state, &request) {
        let body = json!({ "error": "hub_key_required", "message": KEY_REQUIRED });
        return (StatusCode::UNAUTHORIZED, Json(body)).into_response();
    }
    let request = match read_request(request).await {
        Ok(request) => request,
        Err(refused) => return refused,
    };
    let env = state.provider_logins.models_provider_env();
    let Some(selection) = lent_selection(&env, &request.provider, &request.model_id) else {
        return unserved(
            StatusCode::UNPROCESSABLE_ENTITY,
            &request.provider,
            FailureClass::ModelUnavailable,
            "this login hub does not lend this model. If it is a new one, update Ocean on the hub."
                .into(),
        );
    };
    let provider = selection.provider.clone();
    let model = lent_model(&selection, &request);
    let sink = state.runtime.meter_sink();
    let meter = sink.map(|sink| relay_meter(sink, &selection, &request));
    let context = Context {
        system_prompt: request.context.system_prompt,
        messages: request.context.messages,
        tools: request.context.tools,
        dynamic_tool_declarations: request.context.dynamic_tool_declarations,
        tool_choice: request.context.tool_choice,
    };
    let cancel = state.shutdown.child_token();
    let options = StreamOptions {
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
    let config_dir = state.runtime.config_dir();
    let reply = ocean_agent::lend(env, config_dir, provider, &model, &context, options).await;
    let stream = match reply {
        Some(Ok(stream)) => stream,
        Some(Err(error)) => return upstream_refusal(&error, &model.provider),
        None => {
            return unserved(
                StatusCode::CONFLICT,
                &model.provider,
                FailureClass::LoginRejected,
                format!("this login hub has no login for {}.", model.provider),
            )
        }
    };
    let tag = (model.provider, model.id, model.api);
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

/// The other Ocean keeps its own row, and this one shows what its logins gave away.
/// [`ocean_agent::lend`] says which login it was.
fn relay_meter(sink: &MeterSink, selection: &ModelSelection, request: &HubStreamRequest) -> Meter {
    let ModelSelection {
        provider, base_url, ..
    } = selection;
    Meter {
        sink: sink.clone(),
        asker: Asker {
            session: request.options.session_id.clone(),
            ..Asker::new(Purpose::Relay)
        },
        login: ocean_providers::login(provider, base_url, None, PRIMARY_ACCOUNT),
    }
}

/// The model as this Ocean would call it. Its name for the provider and its limits are
/// the caller's, who has fitted the chat to them.
fn lent_model(selection: &ModelSelection, request: &HubStreamRequest) -> Model {
    Model {
        provider: request.provider.clone(),
        supports_images: request.supports_images,
        context_window: request.context_window,
        max_tokens: request.max_tokens,
        ..Model::from_selection(selection)
    }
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
                    native_run: None,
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
    // Only this hub's shutdown cancels a call before the reply opens. The client
    // reads a 503 as an overload, so it asks again.
    if matches!(error, Error::Cancelled) {
        let body = json!({ "error": "hub_shutting_down", "provider": provider });
        return (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response();
    }
    let refusal = HubRefusal::new(provider, error);
    (StatusCode::BAD_GATEWAY, Json(refusal)).into_response()
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use axum::extract::ConnectInfo;
    use http_body_util::BodyExt;
    use ocean_protocol::Message;
    use ocean_providers::ProviderEnv;
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::oneshot;
    use tokio_util::sync::CancellationToken;
    use tower::ServiceExt;

    const OPERATOR_KEY: &str = "test-hub-operator";
    const GLM_AUTH: &str = r#"{"glm":{"api_key":"hub-glm-key"}}"#;
    const FIRST_EVENT: &str = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"},",
        "\"finish_reason\":null}]}\n\n"
    );
    const SECOND_EVENT: &str = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"},",
        "\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
    );

    /// The real router of a hub, its config folder and a key for another machine.
    struct Hub {
        app: axum::Router,
        dir: &'static std::path::Path,
        key: String,
    }

    /// A hub whose GLM is at `upstream` and whose logins are `auth_json`.
    fn hub(upstream: &str, auth_json: &str) -> Hub {
        hub_until(CancellationToken::new(), upstream, auth_json)
    }

    /// The same, until `shutdown`.
    fn hub_until(shutdown: CancellationToken, upstream: &str, auth_json: &str) -> Hub {
        hub_with(shutdown, upstream, auth_json, None)
    }

    /// The same, which measures what it lends.
    fn hub_with(
        shutdown: CancellationToken,
        upstream: &str,
        auth_json: &str,
        meter: Option<MeterSink>,
    ) -> Hub {
        // The fixture must outlive the request it serves: leak the directory.
        let dir: &tempfile::TempDir = Box::leak(Box::new(tempfile::tempdir().unwrap()));
        let auth_file = dir.path().join("auth.json");
        std::fs::write(&auth_file, auth_json).unwrap();
        let vars = [("OCEAN_GLM_BASE_URL".to_string(), upstream.to_string())];
        let mut state = AppState {
            room_operator: Arc::new(crate::room_operator::OperatorIdentity::for_test(
                Some(OPERATOR_KEY),
                vec!["http://127.0.0.1:8790".into()],
            )),
            provider_logins: Arc::new(crate::provider_auth::ProviderLogins::with_provider_env(
                ProviderEnv {
                    vars: vars.into(),
                    auth_file: Some(auth_file),
                    ..ProviderEnv::default()
                },
            )),
            shutdown,
            ..crate::tests::fake_convene_state(dir)
        };
        if let Some(meter) = meter {
            state.runtime = Arc::new((*state.runtime).clone().with_meter(meter));
        }
        Hub {
            app: crate::app_router(Default::default(), Default::default(), true).with_state(state),
            dir: dir.path(),
            key: HubKeys::in_config_dir(dir.path()).add("studio").unwrap(),
        }
    }

    fn payload(provider: &str, model: &str) -> Value {
        let elsewhere = "http://127.0.0.1:9";
        let model = Model::openai_compat(provider, model, elsewhere, 8_192, 1_024);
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

    fn request(key: Option<&str>, body: &Value) -> Request {
        let mut request = Request::post(HUB_STREAM_PATH)
            .header(header::HOST, "127.0.0.1:4780")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(key) = key {
            request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    async fn send(hub: &Hub, request: Request) -> (StatusCode, HeaderMap, String) {
        let response = hub.app.clone().oneshot(request).await.unwrap();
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

    /// What the borrowing Ocean makes of a refusal.
    fn read(status: StatusCode, body: &str) -> Error {
        Error::ProviderError {
            status: status.as_u16(),
            body: body.into(),
        }
    }

    #[tokio::test]
    async fn another_machine_needs_a_hub_key() {
        let hub = hub("http://127.0.0.1:9", "{}");
        let body = payload("glm", "glm-5.4");
        let from = |peer: &str, key: Option<&str>| {
            let mut request = request(key, &body);
            let peer: SocketAddr = format!("{peer}:50000").parse().unwrap();
            request.extensions_mut().insert(ConnectInfo(peer));
            request
        };
        let mut relayed = from("127.0.0.1", Some(OPERATOR_KEY));
        relayed
            .headers_mut()
            .insert("x-forwarded-for", HeaderValue::from_static("192.0.2.7"));
        let mut own_header = from("192.0.2.7", None);
        own_header
            .headers_mut()
            .insert(OPERATOR_HEADER, HeaderValue::from_static(OPERATOR_KEY));
        for (case, request) in [
            ("no key", from("192.0.2.7", None)),
            ("no key, on the hub", from("127.0.0.1", None)),
            ("unknown key", from("192.0.2.7", Some("wrong"))),
            ("operator key", from("192.0.2.7", Some(OPERATOR_KEY))),
            ("operator key in its header", own_header),
            ("operator key through a proxy", relayed),
        ] {
            let (status, _, text) = send(&hub, request).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{case}");
            // An Ocean from before the hub keys shows this text.
            assert!(text.contains("ocean hub key new <name>"), "{case}: {text}");
            assert_eq!(
                read(status, &text).failure().class,
                FailureClass::LoginRejected
            );
        }
        // These pass, and learn that the hub has no login.
        for (case, request) in [
            ("hub key", from("192.0.2.7", Some(&hub.key))),
            (
                "operator key, on the hub",
                from("127.0.0.1", Some(OPERATOR_KEY)),
            ),
        ] {
            let (status, _, text) = send(&hub, request).await;
            assert_eq!(status, StatusCode::CONFLICT, "{case}: {text}");
            let error = read(status, &text);
            assert_eq!(error.failure().class, FailureClass::LoginRejected, "{case}");
            assert!(text.contains("has no login for glm"), "{case}: {text}");
        }
        HubKeys::in_config_dir(hub.dir).remove("studio").unwrap();
        let (status, _, _) = send(&hub, from("192.0.2.7", Some(&hub.key))).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_hub_key_opens_no_other_route() {
        let hub = hub("http://127.0.0.1:9", "{}");
        let ask = |key: &str| {
            Request::get("/v1/devices")
                .header(header::HOST, "127.0.0.1:4780")
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .header(OPERATOR_HEADER, key)
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(send(&hub, ask(OPERATOR_KEY)).await.0, StatusCode::OK);
        assert_eq!(send(&hub, ask(&hub.key)).await.0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn a_model_that_the_hub_does_not_lend_is_refused() {
        let hub = hub("http://127.0.0.1:9", GLM_AUTH);
        for (provider, model) in [
            ("grok", "grok-4.7"),
            ("openai-codex", "gpt-6-astra"),
            ("ollama", "qwen4:35b"),
            ("no-such-provider", "model"),
            ("xai", "no-such-model"),
        ] {
            let request = request(Some(&hub.key), &payload(provider, model));
            let (status, _, text) = send(&hub, request).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{provider}");
            let failure = read(status, &text).failure();
            assert_eq!(
                failure.class,
                FailureClass::ModelUnavailable,
                "{provider}: {text}"
            );
        }
    }

    /// The caller's address, protocol and key are not used.
    #[tokio::test]
    async fn the_hub_decides_where_a_request_goes_and_with_which_login() {
        let upstream = stub(format!("{FIRST_EVENT}{SECOND_EVENT}"), false).await;
        let (elsewhere, seen) = nobody_should_ask().await;
        let hub = hub(&upstream.origin, GLM_AUTH);
        let mut body = payload("glm", "glm-5.4");
        body["base_url"] = json!(elsewhere);
        body["api"] = json!("anthropic-messages");
        body["options"]["base_url"] = json!(elsewhere);
        body["options"]["api_key"] = json!("caller-chosen-key");
        let (status, headers, text) = send(&hub, request(Some(&hub.key), &body)).await;
        assert_eq!(status, StatusCode::OK, "{text}");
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
            Some("Bearer hub-glm-key")
        );
        assert_eq!(seen.load(Ordering::SeqCst), 0);
    }

    /// A server that counts the requests it gets.
    async fn nobody_should_ask() -> (String, Arc<AtomicUsize>) {
        let seen = Arc::new(AtomicUsize::new(0));
        let count = seen.clone();
        let router = axum::Router::new().fallback(move || {
            count.fetch_add(1, Ordering::SeqCst);
            std::future::ready(StatusCode::OK)
        });
        (serve(router).await, seen)
    }

    #[tokio::test]
    async fn a_redirect_of_the_provider_is_not_followed() {
        let (elsewhere, seen) = nobody_should_ask().await;
        for status in [
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::TEMPORARY_REDIRECT,
        ] {
            let location = [(header::LOCATION, elsewhere.clone())];
            let upstream = serve(
                axum::Router::new()
                    .fallback(move || std::future::ready((status, location.clone()))),
            )
            .await;
            let hub = hub(&upstream, GLM_AUTH);
            let request = request(Some(&hub.key), &payload("glm", "glm-5.4"));
            assert_eq!(send(&hub, request).await.0, StatusCode::BAD_GATEWAY);
        }
        assert_eq!(seen.load(Ordering::SeqCst), 0);
    }

    /// The hub's own logins take each other's place, and its memory of their limits
    /// holds from one borrowed request to the next.
    #[tokio::test]
    async fn a_spent_login_of_the_hub_hands_over_to_its_backup() {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let spent = Arc::new(std::sync::Mutex::new(vec!["Bearer main"]));
        let (log, refused) = (asked.clone(), spent.clone());
        let upstream = serve(axum::Router::new().fallback(move |headers: HeaderMap| {
            let login = headers[header::AUTHORIZATION].to_str().unwrap().to_owned();
            let reply = if refused.lock().unwrap().contains(&login.as_str()) {
                let secs = if login == "Bearer main" { 7200 } else { 3600 };
                let error = json!({ "code": "1308", "resets_in_seconds": secs });
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({ "error": error })),
                )
                    .into_response()
            } else {
                format!("{FIRST_EVENT}{SECOND_EVENT}").into_response()
            };
            log.lock().unwrap().push(login);
            std::future::ready(reply)
        }))
        .await;
        let auth = r#"{"glm":{"api_key":"main"},"glm#2":{"api_key":"backup"}}"#;
        let hub = hub(&upstream, auth);
        for _ in 0..2 {
            let request = request(Some(&hub.key), &payload("glm", "glm-5.4"));
            let (status, _, text) = send(&hub, request).await;
            assert_eq!(status, StatusCode::OK, "{text}");
        }
        assert_eq!(
            asked.lock().unwrap().split_off(0),
            ["Bearer main", "Bearer backup", "Bearer backup"]
        );
        // With every login spent, the borrower learns when the first one is back.
        spent.lock().unwrap().push("Bearer backup");
        let request = request(Some(&hub.key), &payload("glm", "glm-5.4"));
        let (status, _, text) = send(&hub, request).await;
        let failure = read(status, &text).failure();
        assert_eq!(failure.class, FailureClass::QuotaSpent, "{text}");
        assert_eq!(failure.resets_in, Some(Duration::from_secs(3600)));
    }

    #[tokio::test]
    async fn a_relayed_request_leaves_a_row_with_the_hubs_login() {
        let upstream = stub(format!("{FIRST_EVENT}{SECOND_EVENT}"), false).await;
        let mut body = payload("glm", "glm-5.4");
        body["options"]["session_id"] = json!("a chat over there");
        let rows = Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = rows.clone();
        let sink = MeterSink::new(move |row| kept.lock().unwrap().push(row));
        let shutdown = CancellationToken::new();
        let hub = hub_with(shutdown, &upstream.origin, GLM_AUTH, Some(sink));
        let (status, _, _) = send(&hub, request(Some(&hub.key), &body)).await;
        assert_eq!(status, StatusCode::OK);
        let rows = rows.lock().unwrap();
        let [row] = &rows[..] else {
            panic!("one row: {rows:?}");
        };
        assert_eq!(row.asker.purpose, Purpose::Relay);
        assert_eq!(row.asker.session.as_deref(), Some("a chat over there"));
        assert_eq!(row.login.provider, "glm");
        assert_eq!(row.login.label.as_deref(), Some(PRIMARY_ACCOUNT));
        assert!(row.login.key.is_some());
        assert_eq!(row.failure, None);
        assert!(!format!("{row:?}").contains("hub-glm-key"));
    }

    /// Axum's default limit is 2 MiB. A chat that fills a 1,000,000-token
    /// window is larger, for example when DeepSeek gets its reasoning back.
    #[tokio::test]
    async fn hub_stream_accepts_a_chat_that_fills_a_large_context_window() {
        let upstream = stub(format!("{FIRST_EVENT}{SECOND_EVENT}"), false).await;
        let hub = hub(&upstream.origin, GLM_AUTH);
        let mut body = payload("glm", "glm-5.4");
        body["context"]["messages"] = json!([
            Message::user_text("x".repeat(4_000_000)),
            Message::user_text("hello"),
        ]);
        let (status, _, text) = send(&hub, request(Some(&hub.key), &body)).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(text.contains(r#""type":"done""#), "{text}");
    }

    /// Over a real connection: the client still sends when the hub knows that it is too much.
    #[tokio::test]
    async fn hub_stream_says_when_a_chat_is_too_large() {
        use ocean_protocol::providers::{hub::HubProvider, Provider as _};

        let hub = hub("http://127.0.0.1:9", GLM_AUTH);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let app = hub.app.into_make_service_with_connect_info::<SocketAddr>();
        let serving = tokio::spawn(async move { axum::serve(listener, app).await });

        let mut model = Model::openai_compat("glm", "glm-5.4", &address, 8_192, 1_024);
        model.api = "ocean-hub".into();
        let context = Context {
            messages: vec![Message::user_text("x".repeat(3 * MAX_BODY_BYTES))],
            ..Context::default()
        };
        let options = StreamOptions {
            api_key: Some(hub.key),
            ..StreamOptions::default()
        };
        let hub = HubProvider::new();
        let reply = hub.stream(&model, &context, &options);
        let reply = tokio::time::timeout(Duration::from_secs(60), reply).await;
        let error = reply.expect("the hub answers").err().expect("too large");
        serving.abort();

        let failure = error.failure();
        assert_eq!(failure.class, FailureClass::BadRequest, "{error}");
        assert!(!failure.wait_helps);
        assert!(
            error.to_string().contains("too large for the login hub"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn hub_stream_aborts_the_upstream_call_when_the_client_disconnects() {
        let upstream = stub(format!("{FIRST_EVENT}{SECOND_EVENT}"), true).await;
        let hub = hub(&upstream.origin, GLM_AUTH);
        let response = hub
            .app
            .oneshot(request(Some(&hub.key), &payload("glm", "glm-5.4")))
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
            let error = ask(hub(&upstream, GLM_AUTH), max_attempts)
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
        let hub = hub_until(shutdown, &upstream, GLM_AUTH);
        let asked = tokio::time::timeout(Duration::from_secs(10), ask(hub, None));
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
            let hub = hub_until(shutdown.clone(), &upstream, GLM_AUTH);
            let mut reply = ask(hub, None).await.expect("the reply opens");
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

    /// One request through `hub`, as a turn on another host sends it.
    async fn ask(
        hub: Hub,
        max_attempts: Option<u32>,
    ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
        use ocean_protocol::{providers::hub::HubProvider, Provider};

        let model = Model {
            api: "ocean-hub".into(),
            ..Model::openai_compat("glm", "glm-5.4", serve(hub.app).await, 8_192, 1_024)
        };
        let options = StreamOptions {
            api_key: Some(hub.key),
            base_url: Some("http://127.0.0.1:9".into()),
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
}
