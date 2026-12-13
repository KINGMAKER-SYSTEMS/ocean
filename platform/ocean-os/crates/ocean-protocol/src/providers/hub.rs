//! Hub relay: a daemon without a provider login relays the model call to a hub
//! daemon that holds the login.
//!
//! Wire format: `POST <model.base_url>/v1/hub/model-stream` with
//! `authorization: Bearer <options.api_key>` (the operator key) and a
//! [`HubStreamRequest`] JSON body. The response is NDJSON: one
//! [`AssistantMessageEvent`] per line, terminated by `done` or `error`.
//!
//! The request never carries `api_key`, `native_cli_*` fields or custom
//! headers: the hub applies its own credentials and policy.

use async_stream::stream;
use async_trait::async_trait;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::error::{Error, Result};
use crate::providers::{unterminated_stream_error, Provider};
use crate::stream::AssistantMessageEventStream;
use crate::types::{
    AssistantMessageEvent, Context, DynamicToolDeclaration, Message, Model, StreamOptions,
    ThinkingLevel, Tool, ToolChoice,
};

/// Path appended to the hub base URL.
pub const HUB_STREAM_PATH: &str = "/v1/hub/model-stream";
/// Env override (positive whole seconds) for the hub connect timeout.
pub const ENV_HUB_CONNECT_TIMEOUT_SECS: &str = "OCEAN_HUB_CONNECT_TIMEOUT_SECS";
/// Default hub connect timeout: a dead hub should fail fast.
pub const DEFAULT_HUB_CONNECT_TIMEOUT_SECS: u64 = 5;

/// Largest single NDJSON event line accepted from the hub (bytes).
pub const MAX_EVENT_BYTES: usize = 16 * 1024 * 1024;

/// Request body relayed to the hub.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubStreamRequest {
    pub provider: String,
    pub model_id: String,
    pub api: String,
    pub base_url: String,
    pub reasoning: bool,
    pub supports_images: bool,
    pub context_window: u32,
    pub max_tokens: u32,
    pub context: HubContext,
    pub options: HubOptions,
}

/// Serializable subset of [`Context`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HubContext {
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(default)]
    pub tools: Vec<Tool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dynamic_tool_declarations: Vec<DynamicToolDeclaration>,
    #[serde(default)]
    pub tool_choice: ToolChoice,
}

/// Serializable subset of [`StreamOptions`]; no credentials, headers or
/// native-CLI fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HubOptions {
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub reasoning: Option<ThinkingLevel>,
    #[serde(default)]
    pub session_id: Option<String>,
}

impl HubStreamRequest {
    pub fn from_parts(model: &Model, context: &Context, options: &StreamOptions) -> Self {
        Self {
            provider: model.provider.clone(),
            model_id: model.id.clone(),
            api: model.api.clone(),
            base_url: model.base_url.clone(),
            reasoning: model.reasoning,
            supports_images: model.supports_images,
            context_window: model.context_window,
            max_tokens: model.max_tokens,
            context: HubContext {
                system_prompt: context.system_prompt.clone(),
                messages: context.messages.clone(),
                tools: context.tools.clone(),
                dynamic_tool_declarations: context.dynamic_tool_declarations.clone(),
                tool_choice: context.tool_choice,
            },
            options: HubOptions {
                temperature: options.temperature,
                max_tokens: options.max_tokens,
                reasoning: options.reasoning,
                session_id: options.session_id.clone(),
            },
        }
    }
}

fn connect_timeout() -> Duration {
    let secs = std::env::var(ENV_HUB_CONNECT_TIMEOUT_SECS)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(DEFAULT_HUB_CONNECT_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

/// Client provider that relays a model call to a hub daemon.
pub struct HubProvider {
    client: reqwest::Client,
    max_event_bytes: usize,
}

impl HubProvider {
    pub fn new() -> Self {
        let client = crate::http::streaming_client_builder()
            .connect_timeout(connect_timeout())
            // The body carries the prompt and transcript: never follow a
            // redirect (307/308 would replay it elsewhere).
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build hub reqwest client");
        Self {
            client,
            max_event_bytes: MAX_EVENT_BYTES,
        }
    }
}

impl Default for HubProvider {
    fn default() -> Self {
        Self::new()
    }
}

fn parse_line(line: &[u8]) -> Result<Option<AssistantMessageEvent>> {
    let text = String::from_utf8_lossy(line);
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    serde_json::from_str(text)
        .map(Some)
        .map_err(|e| Error::InvalidResponse(format!("ocean-hub event line: {e}")))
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
        let url = format!("{}{HUB_STREAM_PATH}", model.base_url.trim_end_matches('/'));
        let body = HubStreamRequest::from_parts(model, context, options);
        let cancel = options.cancel.clone();

        let send = self
            .client
            .post(&url)
            .header("accept", "application/x-ndjson")
            .header("authorization", format!("Bearer {api_key}"))
            .json(&body)
            .send();
        let resp = match &cancel {
            Some(token) => tokio::select! {
                _ = token.cancelled() => return Err(Error::Cancelled),
                r = send => r?,
            },
            None => send.await?,
        };
        let status = resp.status();
        if !status.is_success() {
            let read = resp.text();
            let body = match &cancel {
                Some(token) => tokio::select! {
                    _ = token.cancelled() => return Err(Error::Cancelled),
                    b = read => b.unwrap_or_default(),
                },
                None => read.await.unwrap_or_default(),
            };
            return Err(Error::ProviderError {
                status: status.as_u16(),
                body,
            });
        }

        let mut bytes = resp.bytes_stream();
        let max_event_bytes = self.max_event_bytes;
        let s = stream! {
            let mut buf: Vec<u8> = Vec::new();
            // Bytes of `buf` already known to hold no newline.
            let mut scanned = 0usize;
            loop {
                let next = match &cancel {
                    Some(token) => tokio::select! {
                        _ = token.cancelled() => { yield Err(Error::Cancelled); return; }
                        n = bytes.next() => n,
                    },
                    None => bytes.next().await,
                };
                match next {
                    Some(Ok(chunk)) => buf.extend_from_slice(&chunk),
                    Some(Err(e)) => { yield Err(Error::Http(e)); return; }
                    None => break,
                }
                while let Some(rel) = buf[scanned..].iter().position(|b| *b == b'\n') {
                    let pos = scanned + rel;
                    if pos + 1 > max_event_bytes {
                        yield Err(Error::InvalidResponse(format!(
                            "ocean-hub event line exceeds {max_event_bytes} bytes"
                        )));
                        return;
                    }
                    let line: Vec<u8> = buf.drain(..=pos).collect();
                    scanned = 0;
                    match parse_line(&line) {
                        Ok(None) => {}
                        Ok(Some(event)) => {
                            let terminal = matches!(
                                event,
                                AssistantMessageEvent::Done { .. }
                                    | AssistantMessageEvent::Error { .. }
                            );
                            yield Ok(event);
                            if terminal { return; }
                        }
                        Err(e) => { yield Err(e); return; }
                    }
                }
                scanned = buf.len();
                if scanned > max_event_bytes {
                    yield Err(Error::InvalidResponse(format!(
                        "ocean-hub event line exceeds {max_event_bytes} bytes"
                    )));
                    return;
                }
            }
            // EOF: a final line may lack its newline.
            match parse_line(&buf) {
                Ok(Some(event)) => {
                    let terminal = matches!(
                        event,
                        AssistantMessageEvent::Done { .. } | AssistantMessageEvent::Error { .. }
                    );
                    yield Ok(event);
                    if terminal { return; }
                }
                Ok(None) => {}
                Err(_) => {}
            }
            yield Err(unterminated_stream_error("ocean-hub", "done or error event"));
        };
        Ok(Box::pin(s))
    }

    fn uses_http_transport(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Content, StopReason, Usage};
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn assistant(text: &str) -> crate::types::AssistantMessage {
        crate::types::AssistantMessage {
            content: vec![Content::Text { text: text.into() }],
            api: "ocean-hub".into(),
            provider: "p".into(),
            model: "m".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        }
    }

    fn line(event: &AssistantMessageEvent) -> String {
        format!("{}\n", serde_json::to_string(event).unwrap())
    }

    /// One-shot HTTP stub: returns (base_url, captured raw request).
    async fn stub(response: String) -> (String, Arc<Mutex<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(String::new()));
        let seen = captured.clone();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = sock.read(&mut chunk).await.unwrap();
                raw.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&raw).to_string();
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let len = text[..head_end]
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap())
                        })
                        .unwrap_or(0usize);
                    if raw.len() >= head_end + 4 + len || n == 0 {
                        break;
                    }
                } else if n == 0 {
                    break;
                }
            }
            *seen.lock().unwrap() = String::from_utf8_lossy(&raw).to_string();
            sock.write_all(response.as_bytes()).await.unwrap();
            sock.shutdown().await.ok();
        });
        (format!("http://{addr}"), captured)
    }

    fn ok(body: &str) -> String {
        format!("HTTP/1.1 200 OK\r\ncontent-type: application/x-ndjson\r\nconnection: close\r\n\r\n{body}")
    }

    fn model(base_url: &str) -> Model {
        let mut m = Model::openai_compat("p", "m", base_url, 1000, 100);
        m.api = "ocean-hub".into();
        m
    }

    fn opts() -> StreamOptions {
        StreamOptions {
            api_key: Some("operator-key".into()),
            headers: [("x-secret".to_string(), "h".to_string())].into(),
            native_cli_authorized: true,
            native_cli_cwd: Some("/tmp".into()),
            session_id: Some("s1".into()),
            ..Default::default()
        }
    }

    #[test]
    fn event_round_trip_is_type_tagged() {
        let events = vec![
            AssistantMessageEvent::Start,
            AssistantMessageEvent::TextDelta {
                content_index: 0,
                delta: "hi".into(),
            },
            AssistantMessageEvent::ToolCallEnd {
                content_index: 1,
                id: "c".into(),
                name: "n".into(),
                arguments: json!({"a": 1}),
            },
            AssistantMessageEvent::Done {
                reason: StopReason::Stop,
                message: assistant("x"),
            },
            AssistantMessageEvent::Error {
                reason: StopReason::Error,
                error: assistant("e"),
            },
        ];
        for event in events {
            let value = serde_json::to_value(&event).unwrap();
            assert!(value.get("type").is_some());
            let back: AssistantMessageEvent = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(back).unwrap(), value);
        }
        let v = serde_json::to_value(AssistantMessageEvent::Start).unwrap();
        assert_eq!(v, json!({"type": "start"}));
    }

    #[test]
    fn request_omits_credentials_and_local_fields() {
        let ctx = Context {
            system_prompt: Some("sys".into()),
            tool_choice: ToolChoice::None,
            ..Default::default()
        };
        let req = HubStreamRequest::from_parts(&model("http://hub"), &ctx, &opts());
        let text = serde_json::to_string(&req).unwrap();
        for forbidden in [
            "operator-key",
            "x-secret",
            "native_cli",
            "api_key",
            "headers",
        ] {
            assert!(!text.contains(forbidden), "leaked {forbidden}: {text}");
        }
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["context"]["tool_choice"], "none");
        assert_eq!(value["options"]["session_id"], "s1");
        let back: HubStreamRequest = serde_json::from_value(value).unwrap();
        assert_eq!(back.model_id, "m");
    }

    #[tokio::test]
    async fn streams_events_and_sends_bearer_operator_key() {
        let body = [
            AssistantMessageEvent::Start,
            AssistantMessageEvent::TextDelta {
                content_index: 0,
                delta: "hi".into(),
            },
            AssistantMessageEvent::Done {
                reason: StopReason::Stop,
                message: assistant("hi"),
            },
        ]
        .iter()
        .map(line)
        .collect::<String>();
        let (base, captured) = stub(ok(&body)).await;
        let mut s = HubProvider::new()
            .stream(&model(&base), &Context::default(), &opts())
            .await
            .unwrap();
        let mut got = Vec::new();
        while let Some(ev) = s.next().await {
            got.push(ev.unwrap());
        }
        assert_eq!(got.len(), 3);
        assert!(matches!(got[2], AssistantMessageEvent::Done { .. }));
        let raw = captured.lock().unwrap().to_ascii_lowercase();
        assert!(raw.starts_with("post /v1/hub/model-stream "));
        assert!(raw.contains("authorization: bearer operator-key"));
        assert!(!raw.contains("x-secret"));
        assert!(!raw.contains("native_cli"));
    }

    #[tokio::test]
    async fn unauthorized_maps_to_provider_error() {
        let resp =
            "HTTP/1.1 401 Unauthorized\r\ncontent-length: 4\r\nconnection: close\r\n\r\nnope";
        let (base, _) = stub(resp.into()).await;
        let err = HubProvider::new()
            .stream(&model(&base), &Context::default(), &opts())
            .await
            .err()
            .expect("401 must fail");
        assert!(matches!(err, Error::ProviderError { status: 401, ref body } if body == "nope"));
    }

    #[tokio::test]
    async fn connection_refused_errors_quickly() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let started = std::time::Instant::now();
        let err = HubProvider::new()
            .stream(
                &model(&format!("http://{addr}")),
                &Context::default(),
                &opts(),
            )
            .await
            .err()
            .expect("refused must fail");
        assert!(matches!(err, Error::Http(_)));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn truncated_stream_is_stream_dropped() {
        let body = line(&AssistantMessageEvent::Start)
            + &line(&AssistantMessageEvent::TextDelta {
                content_index: 0,
                delta: "hi".into(),
            });
        let (base, _) = stub(ok(&body)).await;
        let mut s = HubProvider::new()
            .stream(&model(&base), &Context::default(), &opts())
            .await
            .unwrap();
        assert!(s.next().await.unwrap().is_ok());
        assert!(s.next().await.unwrap().is_ok());
        let err = s.next().await.unwrap().unwrap_err();
        assert!(matches!(err, Error::StreamDropped(_)));
        assert!(s.next().await.is_none());
    }

    #[tokio::test]
    async fn oversized_event_line_is_rejected() {
        let (base, _) = stub(ok(&"x".repeat(4096))).await;
        let mut provider = HubProvider::new();
        provider.max_event_bytes = 1024;
        let mut s = provider
            .stream(&model(&base), &Context::default(), &opts())
            .await
            .unwrap();
        let err = s.next().await.unwrap().unwrap_err();
        assert!(matches!(err, Error::InvalidResponse(_)), "{err:?}");
        assert!(s.next().await.is_none());
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let (target, captured) = stub(ok("")).await;
        let resp = format!(
            "HTTP/1.1 307 Temporary Redirect\r\nlocation: {target}/x\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        );
        let (base, _) = stub(resp).await;
        let err = HubProvider::new()
            .stream(&model(&base), &Context::default(), &opts())
            .await
            .err()
            .unwrap();
        assert!(
            matches!(err, Error::ProviderError { status: 307, .. }),
            "{err:?}"
        );
        assert!(captured.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancel_interrupts_stalled_error_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut chunk = [0u8; 4096];
            let _ = sock.read(&mut chunk).await;
            sock.write_all(
                b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 100\r\n\r\npart",
            )
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let token = tokio_util::sync::CancellationToken::new();
        let mut o = opts();
        o.cancel = Some(token.clone());
        let canceller = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            canceller.cancel();
        });
        let started = std::time::Instant::now();
        let err = HubProvider::new()
            .stream(&model(&base), &Context::default(), &o)
            .await
            .err()
            .unwrap();
        assert!(matches!(err, Error::Cancelled), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn hub_route_allows_dynamic_tools_only_for_kimi_k3() {
        let mut m = Model::openai_compat("kimi", "kimi-k3", "http://hub", 1, 1);
        assert!(!m.supports_dynamic_tools_via_hub());
        m.api = "ocean-hub".into();
        assert!(m.supports_dynamic_tools_via_hub());
        m.id = "kimi-k2".into();
        assert!(!m.supports_dynamic_tools_via_hub());
    }

    #[tokio::test]
    async fn missing_operator_key_is_rejected_before_connecting() {
        let err = HubProvider::new()
            .stream(
                &model("http://127.0.0.1:1"),
                &Context::default(),
                &StreamOptions::default(),
            )
            .await
            .err()
            .expect("no key");
        assert!(matches!(err, Error::MissingApiKey(_)));
    }
}
