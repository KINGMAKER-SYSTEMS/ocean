//! Wire types and client for relaying model streams through the Ocean hub.

use std::{sync::OnceLock, time::Duration};

use async_stream::stream;
use async_trait::async_trait;
use futures::StreamExt;
use serde::{Deserialize, Serialize};

use super::{unterminated_stream_error, Provider};
use crate::error::{Error, Result};
use crate::failure::{Failure, FailureClass};
use crate::stream::AssistantMessageEventStream;
use crate::types::{
    AssistantMessage, AssistantMessageEvent, Context, DynamicToolDeclaration, Message, Model,
    StreamOptions, ThinkingLevel, Tool, ToolChoice,
};

pub const HUB_STREAM_PATH: &str = "/v1/hub/model-stream";
pub const ENV_HUB_CONNECT_TIMEOUT_SECS: &str = "OCEAN_HUB_CONNECT_TIMEOUT_SECS";
pub const DEFAULT_HUB_CONNECT_TIMEOUT_SECS: u64 = 5;
pub const MAX_EVENT_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct HubProvider {
    client: reqwest::Client,
}

impl HubProvider {
    pub fn new() -> Self {
        static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
        let client = CLIENT.get_or_init(|| {
            let connect_timeout = std::env::var(ENV_HUB_CONNECT_TIMEOUT_SECS)
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(DEFAULT_HUB_CONNECT_TIMEOUT_SECS);
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .connect_timeout(Duration::from_secs(connect_timeout))
                .pool_idle_timeout(crate::http::IDLE_CONNECTION)
                .build()
                .expect("hub HTTP client configuration is valid")
        });
        Self {
            client: client.clone(),
        }
    }
}

impl Default for HubProvider {
    fn default() -> Self {
        Self::new()
    }
}

/// One event of a reply. An `error` event that carries a [`HubRefusal`] is the
/// error that the same refusal would be before the reply.
fn parse_line(line: &[u8]) -> Result<Option<AssistantMessageEvent>> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.is_empty() {
        return Ok(None);
    }
    if line.len() > MAX_EVENT_BYTES {
        return Err(Error::InvalidResponse(format!(
            "hub event exceeded {MAX_EVENT_BYTES} bytes"
        )));
    }
    match serde_json::from_slice(line)? {
        AssistantMessageEvent::Error {
            error:
                AssistantMessage {
                    error_message: Some(body),
                    ..
                },
            ..
        } if HubRefusal::read(&body).is_some() => Err(Error::ProviderError { status: 502, body }),
        event => Ok(Some(event)),
    }
}

async fn error_body(
    response: reqwest::Response,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<String> {
    let read = async move {
        let mut chunks = response.bytes_stream();
        let mut body = Vec::new();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            if chunk.len() > MAX_EVENT_BYTES.saturating_sub(body.len()) {
                return Err(Error::InvalidResponse(format!(
                    "hub error body exceeded {MAX_EVENT_BYTES} bytes"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(String::from_utf8_lossy(&body).into_owned())
    };
    match cancel {
        Some(cancel) => tokio::select! {
            result = read => result,
            () = cancel.cancelled() => Err(Error::Cancelled),
        },
        None => read.await,
    }
}

#[async_trait]
impl Provider for HubProvider {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> Result<AssistantMessageEventStream> {
        let api_key = options
            .api_key
            .as_deref()
            .filter(|key| !key.is_empty())
            .ok_or_else(|| Error::MissingApiKey("ocean-hub".into()))?;
        let base_url = if options.hub_upstream_api.is_some() {
            &model.base_url
        } else {
            options.base_url.as_deref().unwrap_or(&model.base_url)
        }
        .trim_end_matches('/');
        let request = self
            .client
            .post(format!("{base_url}{HUB_STREAM_PATH}"))
            .bearer_auth(api_key)
            .header("accept", "application/x-ndjson")
            .json(&HubStreamRequest::new(model, context, options));
        crate::meter::sending();
        let send = request.send();
        let response = match options.cancel.as_ref() {
            Some(cancel) => tokio::select! {
                result = send => result?,
                () = cancel.cancelled() => return Err(Error::Cancelled),
            },
            None => send.await?,
        };
        let status = response.status();
        if !status.is_success() {
            let body = error_body(response, options.cancel.as_ref()).await?;
            let attempts = HubRefusal::read(&body).and_then(|refusal| refusal.attempts);
            let error = Error::ProviderError {
                status: status.as_u16(),
                body,
            };
            return Err(match attempts {
                Some(attempts) => Error::RetryExhausted {
                    attempts,
                    retry_after: None,
                    source: Box::new(error),
                },
                None => error,
            });
        }

        let cancel = options.cancel.clone();
        Ok(stream! {
            let mut chunks = response.bytes_stream();
            let mut pending = Vec::new();
            loop {
                let next = match cancel.as_ref() {
                    Some(cancel) => tokio::select! {
                        chunk = chunks.next() => chunk,
                        () = cancel.cancelled() => { yield Err(Error::Cancelled); return; },
                    },
                    None => chunks.next().await,
                };
                let Some(chunk) = next else { break };
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => { yield Err(Error::from(error)); return; }
                };
                pending.extend_from_slice(&chunk);
                while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
                    let mut rest = pending.split_off(newline + 1);
                    std::mem::swap(&mut pending, &mut rest);
                    rest.truncate(newline);
                    match parse_line(&rest) {
                        Ok(Some(event)) => {
                            if matches!(event, AssistantMessageEvent::Done { .. } | AssistantMessageEvent::Error { .. }) {
                                crate::http::read_to_end(chunks);
                                yield Ok(event);
                                return;
                            }
                            yield Ok(event);
                        }
                        Ok(None) => {}
                        Err(error) => { yield Err(error); return; }
                    }
                }
                if pending.len() > MAX_EVENT_BYTES {
                    yield Err(Error::InvalidResponse(format!("hub event exceeded {MAX_EVENT_BYTES} bytes")));
                    return;
                }
            }
            let mut terminal = false;
            if !pending.is_empty() {
                match parse_line(&pending) {
                    Ok(Some(event)) => {
                        terminal = matches!(event, AssistantMessageEvent::Done { .. } | AssistantMessageEvent::Error { .. });
                        yield Ok(event);
                    }
                    Ok(None) => {}
                    Err(error) => { yield Err(error); return; }
                }
            }
            if !terminal {
                yield Err(unterminated_stream_error("Ocean Hub", "Done/Error"));
            }
        }.boxed())
    }

    fn uses_http_transport(&self) -> bool {
        true
    }
}

/// The hub looks `provider` and `model_id` up in its own table. `api` and `base_url`
/// say what this side would call, which only a hub from before that reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubStreamRequest {
    pub provider: String,
    pub model_id: String,
    pub api: String,
    pub base_url: String,
    /// Whether the model thinks. A hub refuses a request without it.
    pub reasoning: bool,
    pub supports_images: bool,
    pub context_window: u32,
    pub max_tokens: u32,
    pub context: HubContext,
    pub options: HubOptions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubContext {
    pub system_prompt: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<Tool>,
    pub tool_choice: ToolChoice,
    pub dynamic_tool_declarations: Vec<DynamicToolDeclaration>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubOptions {
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub reasoning: Option<ThinkingLevel>,
    pub session_id: Option<String>,
    /// The most requests that the hub may send to the provider for this one.
    pub max_attempts: Option<u32>,
}

const PROVIDER_ERROR: &str = "hub_provider_error";

/// What the hub answers when the provider behind it refuses a request: what the
/// refusal means, never the provider's own text or status. A bare 401 would look
/// as if the hub had refused its own key. Before the reply it is the body of
/// a 502, inside a reply the `error_message` of the `error` event. A request that the
/// hub itself cannot serve gets one with a `message`.
#[derive(Debug, Serialize, Deserialize)]
pub struct HubRefusal {
    error: String,
    provider: String,
    pub(crate) failure: Failure,
    /// How many requests the hub sent, when it gave up repeating them.
    attempts: Option<u32>,
    /// The hub's own words for a person.
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

impl HubRefusal {
    pub fn new(provider: &str, error: &Error) -> Self {
        Self {
            error: PROVIDER_ERROR.into(),
            provider: provider.into(),
            failure: error.failure(),
            attempts: match error {
                Error::RetryExhausted { attempts, .. } => Some(*attempts),
                _ => None,
            },
            message: None,
        }
    }

    /// The hub cannot serve this request, for a reason that waiting does not change.
    pub fn unserved(provider: &str, class: FailureClass, message: String) -> Self {
        Self {
            error: PROVIDER_ERROR.into(),
            provider: provider.into(),
            failure: Failure {
                class,
                resets_in: None,
                wait_helps: false,
            },
            attempts: None,
            message: Some(message),
        }
    }

    /// `None` for any other body, also that of a hub too old to say why.
    pub(crate) fn read(body: &str) -> Option<Self> {
        serde_json::from_str(body)
            .ok()
            .filter(|refusal: &Self| refusal.error == PROVIDER_ERROR)
    }
}

impl HubStreamRequest {
    pub fn new(model: &Model, context: &Context, options: &StreamOptions) -> Self {
        Self {
            provider: model.provider.clone(),
            model_id: model.id.clone(),
            api: options
                .hub_upstream_api
                .as_ref()
                .unwrap_or(&model.api)
                .clone(),
            base_url: options
                .base_url
                .clone()
                .unwrap_or_else(|| model.base_url.clone()),
            reasoning: !model.thinking.is_empty(),
            supports_images: model.supports_images,
            context_window: model.context_window,
            max_tokens: model.max_tokens,
            context: HubContext {
                system_prompt: context.system_prompt.clone(),
                messages: context.messages.clone(),
                tools: context.tools.clone(),
                tool_choice: context.tool_choice,
                dynamic_tool_declarations: context.dynamic_tool_declarations.clone(),
            },
            options: HubOptions {
                temperature: options.temperature,
                max_tokens: options.max_tokens,
                reasoning: options.reasoning,
                session_id: options.session_id.clone(),
                max_attempts: options
                    .retry_config
                    .as_ref()
                    .map(|config| config.max_attempts),
            },
        }
    }
}

impl From<(&Model, &Context, &StreamOptions)> for HubStreamRequest {
    fn from((model, context, options): (&Model, &Context, &StreamOptions)) -> Self {
        Self::new(model, context, options)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use futures::StreamExt;
    use serde_json::{json, Value};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::{oneshot, Notify};

    use super::*;
    use crate::types::{StopReason, Usage};

    fn message() -> AssistantMessage {
        AssistantMessage {
            content: Vec::new(),
            api: "ocean-hub".into(),
            provider: "kimi".into(),
            model: "kimi-k3".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            native_run: None,
            timestamp: 0,
        }
    }

    fn model(base_url: String) -> Model {
        Model {
            api: "ocean-hub".into(),
            ..Model::openai_compat("kimi", "kimi-k3", base_url, 262_144, 32_768)
        }
    }

    fn options() -> StreamOptions {
        StreamOptions {
            api_key: Some("operator-key".into()),
            ..StreamOptions::default()
        }
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> Vec<u8> {
        let mut request = Vec::new();
        let header_end = loop {
            let mut buffer = [0; 4096];
            let count = socket.read(&mut buffer).await.expect("read request");
            assert!(count > 0, "request ended before headers");
            request.extend_from_slice(&buffer[..count]);
            if let Some(index) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                break index + 4;
            }
        };
        let headers = String::from_utf8_lossy(&request[..header_end]);
        let content_length = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length: ")
                    .map(str::to_owned)
            })
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        while request.len() < header_end + content_length {
            let mut buffer = [0; 4096];
            let count = socket.read(&mut buffer).await.expect("read request body");
            assert!(count > 0, "request body ended early");
            request.extend_from_slice(&buffer[..count]);
        }
        request
    }

    async fn server(response: Vec<u8>) -> (String, oneshot::Receiver<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
        let address = listener.local_addr().expect("stub address");
        let (request_tx, request_rx) = oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let request = read_request(&mut socket).await;
            let _ = request_tx.send(request);
            socket.write_all(&response).await.expect("write response");
        });
        (format!("http://{address}"), request_rx)
    }

    fn response(status: &str, body: &[u8]) -> Vec<u8> {
        let mut response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/x-ndjson\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        response
    }

    #[tokio::test]
    async fn hub_success_stream_sends_bearer_key() {
        let done = serde_json::to_string(&AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            message: message(),
        })
        .expect("encode event");
        let body = format!("{{\"type\":\"start\"}}\n{done}\n");
        let (base_url, request_rx) = server(response("200 OK", body.as_bytes())).await;
        let options = StreamOptions {
            base_url: Some("https://api.moonshot.ai/v1".into()),
            hub_upstream_api: Some("openai-completions".into()),
            ..options()
        };
        let mut stream = HubProvider::new()
            .stream(&model(base_url), &Context::default(), &options)
            .await
            .expect("open stream");
        assert!(matches!(
            stream.next().await,
            Some(Ok(AssistantMessageEvent::Start))
        ));
        assert!(matches!(
            stream.next().await,
            Some(Ok(AssistantMessageEvent::Done { .. }))
        ));
        assert!(stream.next().await.is_none());
        let request =
            String::from_utf8(request_rx.await.expect("captured request")).expect("utf8 request");
        assert!(request.starts_with("POST /v1/hub/model-stream HTTP/1.1\r\n"));
        let (_, body) = request.split_once("\r\n\r\n").unwrap();
        let payload: HubStreamRequest = serde_json::from_str(body).unwrap();
        assert_eq!(payload.api, "openai-completions");
        assert_eq!(payload.base_url, "https://api.moonshot.ai/v1");
        assert!(request
            .to_ascii_lowercase()
            .contains("authorization: bearer operator-key\r\n"));
        assert!(
            !request.contains("operator-key\""),
            "key leaked into JSON body"
        );
    }

    #[tokio::test]
    async fn hub_401_maps_to_provider_error() {
        let (base_url, _) = server(response("401 Unauthorized", b"bad key")).await;
        let result = HubProvider::new()
            .stream(&model(base_url), &Context::default(), &options())
            .await;
        let Err(error) = result else {
            panic!("401 must fail");
        };
        assert!(
            matches!(error, Error::ProviderError { status: 401, ref body } if body == "bad key")
        );
    }

    /// A refusal from the provider behind the hub means the same on this side,
    /// and one that the hub has already repeated is not taken for a first try.
    #[tokio::test]
    async fn hub_refusal_keeps_the_meaning_of_the_providers() {
        let refused = |status, body: &str| Error::ProviderError {
            status,
            body: body.into(),
        };
        let exhausted = |retry_after, status| Error::RetryExhausted {
            attempts: 3,
            retry_after,
            source: Box::new(refused(status, "PROVIDER TEXT")),
        };
        for sent in [
            refused(
                429,
                r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":7200}}"#,
            ),
            refused(402, "PROVIDER TEXT"),
            refused(401, "PROVIDER TEXT"),
            refused(400, "PROVIDER TEXT"),
            exhausted(None, 503),
            exhausted(Some(Duration::from_millis(41_500)), 429),
            exhausted(Some(crate::retry::NEVER), 503),
            Error::InvalidResponse("PROVIDER TEXT".into()),
        ] {
            let body = serde_json::to_vec(&HubRefusal::new("kimi", &sent)).unwrap();
            let (base_url, _) = server(response("502 Bad Gateway", &body)).await;
            let received = HubProvider::new()
                .stream(&model(base_url), &Context::default(), &options())
                .await
                .err()
                .expect("a refusal");
            assert_eq!(received.failure(), sent.failure(), "{sent}");
            assert_eq!(received.http_status(), Some(502), "{sent}");
            assert_eq!(
                matches!(received, Error::RetryExhausted { attempts: 3, .. }),
                matches!(sent, Error::RetryExhausted { .. }),
                "{sent}"
            );
            assert!(!received.to_string().contains("PROVIDER TEXT"), "{sent}");
        }
    }

    /// Hosts and their hub are updated one after the other.
    #[tokio::test]
    async fn hub_refusal_without_a_reason_reads_by_its_status() {
        let body = br#"{"error":"hub_provider_error","provider":"kimi"}"#;
        let (base_url, _) = server(response("502 Bad Gateway", body)).await;
        let error = HubProvider::new()
            .stream(&model(base_url), &Context::default(), &options())
            .await
            .err()
            .expect("a refusal");
        assert_eq!(error.failure().class, crate::FailureClass::Overloaded);
        assert!(matches!(error, Error::ProviderError { status: 502, .. }));
    }

    #[tokio::test]
    async fn hub_connection_refused_returns_error() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("reserve port");
        let address = listener.local_addr().expect("reserved address");
        drop(listener);
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            HubProvider::new().stream(
                &model(format!("http://{address}")),
                &Context::default(),
                &options(),
            ),
        )
        .await
        .expect("connect failure must be quick");
        assert!(matches!(result, Err(Error::Http(_))));
    }

    #[tokio::test]
    async fn hub_truncated_stream_is_stream_dropped() {
        let (base_url, _) = server(response("200 OK", b"{\"type\":\"start\"}\n")).await;
        let stream = HubProvider::new()
            .stream(&model(base_url), &Context::default(), &options())
            .await
            .expect("open stream");
        let events: Vec<_> = stream.collect().await;
        assert!(matches!(events.last(), Some(Err(Error::StreamDropped(_)))));
    }

    #[tokio::test]
    async fn hub_rejects_oversized_line() {
        let body = vec![b'x'; MAX_EVENT_BYTES + 1];
        let (base_url, _) = server(response("200 OK", &body)).await;
        let mut stream = HubProvider::new()
            .stream(&model(base_url), &Context::default(), &options())
            .await
            .expect("open stream");
        assert!(matches!(
            stream.next().await,
            Some(Err(Error::InvalidResponse(_)))
        ));
    }

    #[test]
    fn parse_line_returns_none_for_empty_and_lone_cr() {
        assert!(matches!(parse_line(b""), Ok(None)));
        assert!(matches!(parse_line(b"\r"), Ok(None)));
    }

    #[test]
    fn parse_line_decodes_event_with_and_without_trailing_cr() {
        let event = AssistantMessageEvent::TextStart { content_index: 3 };
        let line = serde_json::to_vec(&event).expect("encode event");
        assert!(matches!(
            parse_line(&line),
            Ok(Some(AssistantMessageEvent::TextStart { content_index: 3 }))
        ));
        let mut crlf = line;
        crlf.push(b'\r');
        assert!(matches!(
            parse_line(&crlf),
            Ok(Some(AssistantMessageEvent::TextStart { content_index: 3 }))
        ));
    }

    #[test]
    fn parse_line_rejects_malformed_json() {
        assert!(matches!(
            parse_line(b"{\"type\": \"start\""),
            Err(Error::Json(_))
        ));
        assert!(matches!(parse_line(b"not json"), Err(Error::Json(_))));
    }

    #[test]
    fn parse_line_rejects_line_exceeding_max_event_bytes() {
        let line = vec![b'x'; MAX_EVENT_BYTES + 1];
        let Err(Error::InvalidResponse(message)) = parse_line(&line) else {
            panic!("line over the byte limit must fail");
        };
        assert!(
            message.contains(&MAX_EVENT_BYTES.to_string()),
            "error must mention the byte limit: {message}"
        );
    }

    #[tokio::test]
    async fn hub_does_not_follow_redirects() {
        let redirect = b"HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:9/secret\r\ncontent-length: 0\r\n\r\n".to_vec();
        let (base_url, _) = server(redirect).await;
        let result = HubProvider::new()
            .stream(&model(base_url), &Context::default(), &options())
            .await;
        let Err(error) = result else {
            panic!("redirect must be returned");
        };
        assert!(matches!(error, Error::ProviderError { status: 302, .. }));
    }

    #[tokio::test]
    async fn hub_cancel_interrupts_stalled_error_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
        let address = listener.local_addr().expect("stub address");
        let hold = Arc::new(Notify::new());
        let server_hold = hold.clone();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let _ = read_request(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\ncontent-type: text/plain\r\n\r\npartial")
                .await
                .expect("write partial error");
            server_hold.notified().await;
        });
        let cancel = tokio_util::sync::CancellationToken::new();
        let mut stream_options = options();
        stream_options.cancel = Some(cancel.clone());
        let task = tokio::spawn(async move {
            HubProvider::new()
                .stream(
                    &model(format!("http://{address}")),
                    &Context::default(),
                    &stream_options,
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("cancellation must interrupt body")
            .expect("task join");
        assert!(matches!(result, Err(Error::Cancelled)));
        hold.notify_one();
    }

    #[tokio::test]
    async fn hub_rejects_missing_key_before_connecting() {
        let mut stream_options = options();
        stream_options.api_key = None;
        let result = HubProvider::new()
            .stream(
                &model("http://127.0.0.1:9".into()),
                &Context::default(),
                &stream_options,
            )
            .await;
        assert!(
            matches!(result, Err(Error::MissingApiKey(ref provider)) if provider == "ocean-hub")
        );
    }

    #[test]
    fn assistant_message_events_round_trip_with_type_tags() {
        let events = vec![
            AssistantMessageEvent::NativeProgress {
                usage: Usage::default(),
            },
            AssistantMessageEvent::NativeToolStart {
                id: "1".into(),
                name: "shell".into(),
                arguments: json!({}),
            },
            AssistantMessageEvent::NativeToolEnd {
                id: "1".into(),
                name: "shell".into(),
                is_error: false,
            },
            AssistantMessageEvent::Start,
            AssistantMessageEvent::TextStart { content_index: 0 },
            AssistantMessageEvent::TextDelta {
                content_index: 0,
                delta: "a".into(),
            },
            AssistantMessageEvent::TextEnd {
                content_index: 0,
                content: "a".into(),
            },
            AssistantMessageEvent::ThinkingStart { content_index: 0 },
            AssistantMessageEvent::ThinkingDelta {
                content_index: 0,
                delta: "b".into(),
            },
            AssistantMessageEvent::ThinkingEnd {
                content_index: 0,
                content: "b".into(),
            },
            AssistantMessageEvent::ToolCallStart {
                content_index: 0,
                id: "2".into(),
                name: "read".into(),
            },
            AssistantMessageEvent::ToolCallDelta {
                content_index: 0,
                delta: "{}".into(),
            },
            AssistantMessageEvent::ToolCallEnd {
                content_index: 0,
                id: "2".into(),
                name: "read".into(),
                arguments: json!({}),
            },
            AssistantMessageEvent::Done {
                reason: StopReason::Stop,
                message: message(),
            },
            AssistantMessageEvent::Error {
                reason: StopReason::Error,
                error: message(),
            },
        ];

        for event in events {
            let encoded = serde_json::to_value(&event).expect("serialize event");
            assert!(encoded.get("type").and_then(Value::as_str).is_some());
            let decoded: AssistantMessageEvent =
                serde_json::from_value(encoded.clone()).expect("deserialize event");
            assert_eq!(
                serde_json::to_value(decoded).expect("reserialize event"),
                encoded
            );
        }
    }

    #[test]
    fn hub_request_excludes_local_transport_and_secret_fields() {
        let model = model("https://hub.example".into());
        let options = StreamOptions {
            api_key: Some("secret".into()),
            native_cli_authorized: true,
            native_cli_cwd: Some("/private/work".into()),
            headers: [("authorization".into(), "secret".into())].into(),
            ..StreamOptions::default()
        };

        let encoded =
            serde_json::to_value(HubStreamRequest::new(&model, &Context::default(), &options))
                .expect("serialize request");
        fn assert_safe_keys(value: &Value) {
            match value {
                Value::Object(object) => {
                    for (key, value) in object {
                        assert_ne!(key, "api_key");
                        assert!(!key.contains("native_cli"));
                        assert_ne!(key, "headers");
                        assert_safe_keys(value);
                    }
                }
                Value::Array(values) => values.iter().for_each(assert_safe_keys),
                _ => {}
            }
        }
        assert_safe_keys(&encoded);
        assert!(model.supports_dynamic_tools_via_hub());
    }
}
