//! In-loop round retry tests.
//!
//! Provider round timing and replay through the runtime's normal entry point.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::{stream, StreamExt};
use ocean_protocol::retry::{with_retry_observed, Attempt, RetryConfig};
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context,
    Error as ProtocolError, Message, Model, Provider, StopReason, StreamOptions, Usage,
};
use ocean_runtime::types::{AgentConfig, AgentEvent, AgentTool, AgentToolResult, RetryScope};
use serde_json::{json, Value};
use tokio::sync::mpsc;

fn assistant_msg(content: Vec<Content>, stop: StopReason) -> AssistantMessage {
    AssistantMessage {
        content,
        api: "mock".into(),
        provider: "mock".into(),
        model: "mock".into(),
        usage: Usage::default(),
        stop_reason: stop,
        error_message: None,
        native_run: None,
        timestamp: 0,
    }
}

fn done(content: Vec<Content>, stop: StopReason) -> AssistantMessageEvent {
    AssistantMessageEvent::Done {
        reason: stop,
        message: assistant_msg(content, stop),
    }
}

fn text_delta(s: &str) -> AssistantMessageEvent {
    AssistantMessageEvent::TextDelta {
        content_index: 0,
        delta: s.into(),
    }
}

fn thinking_delta(s: &str) -> AssistantMessageEvent {
    AssistantMessageEvent::ThinkingDelta {
        content_index: 0,
        delta: s.into(),
    }
}

/// A scripted upstream availability failure. Real transport drops are covered
/// by the local-socket tests below.
fn transient_err() -> ProtocolError {
    ProtocolError::ProviderError {
        status: 529,
        body: "overloaded".into(),
    }
}

fn user(s: &str) -> Message {
    Message::user_text(s)
}

/// A provider that fails the first `fail_first` stream calls with a scripted
/// error sequence, then serves a clean final answer.
struct FlakyProvider {
    calls: AtomicUsize,
    fail_first: usize,
    /// Events yielded on a failing call BEFORE the error (e.g. a text delta to
    /// simulate a partially-streamed round).
    pre_error_events: Vec<AssistantMessageEvent>,
    error_is_transient: bool,
}

impl FlakyProvider {
    fn clean_failures(n: usize) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            fail_first: n,
            pre_error_events: Vec::new(),
            error_is_transient: true,
        }
    }
    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Provider for FlakyProvider {
    async fn stream(
        &self,
        _model: &Model,
        _context: &Context,
        _options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call < self.fail_first {
            let mut events: Vec<ocean_protocol::Result<AssistantMessageEvent>> =
                self.pre_error_events.clone().into_iter().map(Ok).collect();
            if self.error_is_transient {
                events.push(Err(transient_err()));
            } else {
                // A provider-reported error frame (content block, refusal…) —
                // deterministic, must NOT be retried.
                events.push(Ok(AssistantMessageEvent::Error {
                    reason: StopReason::Error,
                    error: AssistantMessage {
                        error_message: Some("content blocked".into()),
                        ..assistant_msg(vec![], StopReason::Error)
                    },
                }));
            }
            return Ok(Box::pin(stream::iter(events)));
        }
        let events = vec![
            Ok(text_delta("recovered")),
            Ok(done(vec![Content::text("recovered")], StopReason::Stop)),
        ];
        Ok(Box::pin(stream::iter(events)))
    }
}

fn config(provider: Arc<FlakyProvider>) -> AgentConfig {
    AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
        .with_session_id("retry")
        .with_provider(provider)
}

// ===========================================================================
// 1 — Clean-round transient failure: retried, turn succeeds. Two failures then
// success exercises more than one retry (budget is 3 attempts).
// ===========================================================================
#[tokio::test]
async fn clean_round_transient_failure_is_retried_to_success() {
    let provider = Arc::new(FlakyProvider::clean_failures(2));
    let cfg = config(provider.clone());

    let (tx, mut rx) = mpsc::unbounded_channel();
    let start = tokio::time::Instant::now();
    let run = ocean_runtime::run_agent(&cfg, user("hi"), Some(tx))
        .await
        .expect("two clean transient failures must be retried to success");

    // Three provider calls: fail, fail, succeed.
    assert_eq!(provider.call_count(), 3);
    // Backoff actually waited (500ms + 1s = 1.5s minimum).
    assert!(
        start.elapsed() >= std::time::Duration::from_millis(1400),
        "expected backoff delays before the retries, elapsed {:?}",
        start.elapsed()
    );
    // The final answer landed.
    let last_text = run
        .messages
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::Assistant(a) => a.content.iter().find_map(|c| c.as_text()),
            _ => None,
        })
        .expect("final assistant text");
    assert_eq!(last_text, "recovered");
    // No duplicated text deltas from the failed attempts (they streamed nothing).
    let mut deltas = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let AgentEvent::TextDelta { delta, .. } = ev {
            deltas.push(delta);
        }
    }
    assert_eq!(
        deltas,
        vec!["recovered"],
        "only the successful attempt's text may reach the sink"
    );
}

// ===========================================================================
// 2 — A round that already streamed text is replayed once, like a dropped
// stream: its partial text is not part of the answer. A second failure is final.
// ===========================================================================
#[tokio::test(start_paused = true)]
async fn a_partially_streamed_round_is_replayed_once() {
    for (fail_first, expected_answer) in [(1, Some("recovered")), (2, None)] {
        let provider = Arc::new(FlakyProvider {
            calls: AtomicUsize::new(0),
            fail_first,
            pre_error_events: vec![text_delta("partial ")],
            error_is_transient: true,
        });
        let run = ocean_runtime::run_agent(&config(provider.clone()), user("hi"), None).await;
        assert_eq!(provider.call_count(), 2);
        match (run, expected_answer) {
            (Ok(run), Some(expected)) => assert!(matches!(
                run.messages.as_slice(),
                [Message::User { .. }, Message::Assistant(answer)]
                    if answer.content.len() == 1 && answer.content[0].as_text() == Some(expected)
            )),
            (Err(error), None) => assert!(error.to_string().contains("overloaded"), "{error}"),
            (run, _) => panic!("{fail_first}: {:?}", run.map(|run| run.messages)),
        }
    }
}

// ===========================================================================
// 3 — A non-transient failure (provider error frame — content block, refusal)
// is NOT retried even on a clean round.
// ===========================================================================
#[tokio::test]
async fn non_transient_error_is_not_retried() {
    let provider = Arc::new(FlakyProvider {
        calls: AtomicUsize::new(0),
        fail_first: 1,
        pre_error_events: Vec::new(),
        error_is_transient: false,
    });
    let cfg = config(provider.clone());

    let err = ocean_runtime::run_agent(&cfg, user("hi"), None)
        .await
        .err()
        .expect("a provider error frame must fail the turn");
    assert!(format!("{err}").contains("content blocked"));
    assert_eq!(
        provider.call_count(),
        1,
        "a deterministic provider error must not be re-attempted"
    );
}

// ===========================================================================
// 4 — Bounded budget: a provider that always fails transiently exhausts the
// 3-attempt budget and the turn fails with the underlying error.
// ===========================================================================
#[tokio::test]
async fn persistent_transient_failure_exhausts_budget_and_fails() {
    let provider = Arc::new(FlakyProvider::clean_failures(usize::MAX));
    let cfg = config(provider.clone());

    let err = ocean_runtime::run_agent(&cfg, user("hi"), None)
        .await
        .err()
        .expect("persistent failure must eventually fail the turn");
    assert!(
        format!("{err}").contains("overloaded"),
        "the underlying error must surface after the budget, got: {err}"
    );
    assert_eq!(
        provider.call_count(),
        3,
        "exactly three provider calls, then give up"
    );
}

/// Refuses every request before the stream opens.
struct RefusingProvider {
    calls: AtomicUsize,
    refusal: fn() -> ProtocolError,
}

#[async_trait]
impl Provider for RefusingProvider {
    async fn stream(
        &self,
        _model: &Model,
        _context: &Context,
        _options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err((self.refusal)())
    }
}

/// A spent quota is final, and so is a request loop that already used all its
/// attempts: the round loop sends neither again. A plain rate limit still gets
/// its round attempts.
#[tokio::test(start_paused = true)]
async fn a_spent_quota_and_an_exhausted_request_loop_are_sent_once() {
    fn spent() -> ProtocolError {
        ProtocolError::ProviderError {
            status: 429,
            body: r#"{"error":{"type":"usage_limit_reached"}}"#.into(),
        }
    }
    fn limited() -> ProtocolError {
        ProtocolError::ProviderError {
            status: 429,
            body: "slow down".into(),
        }
    }
    fn exhausted() -> ProtocolError {
        ProtocolError::RetryExhausted {
            attempts: 3,
            retry_after: None,
            source: Box::new(limited()),
        }
    }
    let cases: [(fn() -> ProtocolError, usize); 3] = [(spent, 1), (exhausted, 1), (limited, 3)];
    for (refusal, expected_calls) in cases {
        let provider = Arc::new(RefusingProvider {
            calls: AtomicUsize::new(0),
            refusal,
        });
        let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
            .with_provider(provider.clone());
        let error = ocean_runtime::run_agent(&cfg, user("hi"), None)
            .await
            .err()
            .expect("every request is refused");
        assert_eq!(
            provider.calls.load(Ordering::SeqCst),
            expected_calls,
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!("provider error: {}", refusal()),
            "the text a client sees is unchanged"
        );
    }
}

/// Read one whole HTTP request, so closing the socket afterwards is clean.
async fn read_request(socket: &mut tokio::net::TcpStream) {
    use tokio::io::AsyncReadExt;

    let mut request = Vec::new();
    let mut buf = [0; 4096];
    loop {
        let n = socket.read(&mut buf).await.unwrap();
        assert!(n > 0);
        request.extend_from_slice(&buf[..n]);
        if let Some(end) = request.windows(4).position(|b| b == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&request[..end]);
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            if request.len() >= end + 4 + length {
                break;
            }
        }
    }
}

/// Exercise the actual HTTP/SSE collector rather than substituting a 5xx for
/// reqwest's body error, both before and after a visible delta.
async fn socket_drop_round(partial: bool) {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = calls.clone();
    let server = async move {
        for attempt in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            server_calls.fetch_add(1, Ordering::SeqCst);
            read_request(&mut socket).await;
            let body = if attempt > 0 {
                "data: {\"choices\":[{\"delta\":{\"content\":\"recovered\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
            } else if partial {
                "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n"
            } else {
                ": keepalive\n\n"
            };
            // First response closes before the declared body is complete. This
            // produces EventStreamError::Transport, not a clean SSE EOF.
            let length = body.len() + if attempt == 0 { 100 } else { 0 };
            socket.write_all(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            ).as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
    };
    let mut model = Model::openai_gpt_4o_mini();
    model.base_url = format!("http://{address}");
    let mut cfg = AgentConfig::new(model, "test");
    cfg.stream_options.api_key = Some("synthetic-key".into());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let probe = async {
        ocean_runtime::run_agent(&cfg, user("hi"), Some(tx))
            .await
            .expect("a transport drop must be retried");
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(server, probe);
    })
    .await
    .expect("local round retry fixture timed out");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let mut text = String::new();
    let mut retries = 0;
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::TextDelta { delta, .. } => text.push_str(&delta),
            AgentEvent::ProviderRetrying {
                scope: RetryScope::Round,
                reason,
                ..
            } => {
                assert_eq!(reason, "stream dropped");
                text.clear();
                retries += 1;
            }
            _ => {}
        }
    }
    assert_eq!(text, "recovered");
    assert_eq!(retries, 1);
}

#[tokio::test]
async fn clean_round_socket_drop_is_retried() {
    socket_drop_round(false).await;
}

#[tokio::test]
async fn partially_streamed_socket_drop_is_retried() {
    socket_drop_round(true).await;
}

/// Run one turn against a local server that answers each request with the next
/// of `replies` as an SSE stream, and repeats the last one. Returns the number
/// of requests, the outcome and the reasons of the round retries.
async fn run_replies(
    mut model: Model,
    replies: &[Value],
) -> (
    usize,
    ocean_runtime::Result<ocean_runtime::AgentRun>,
    Vec<String>,
) {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    model.base_url = format!("http://{}", listener.local_addr().unwrap());
    let mut cfg = AgentConfig::new(model, "test");
    cfg.stream_options.api_key = Some("synthetic-key".into());
    let mut calls = 0;
    let server = async {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_request(&mut socket).await;
            let reply = &replies[calls.min(replies.len() - 1)];
            calls += 1;
            let body = format!("data: {reply}\n\n");
            socket.write_all(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ).as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let run = tokio::select! {
        run = ocean_runtime::run_agent(&cfg, user("hi"), Some(tx)) => run,
        () = server => unreachable!("the server never stops by itself"),
        () = tokio::time::sleep(Duration::from_secs(60)) => panic!("local round fixture timed out"),
    };
    let mut reasons = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::ProviderRetrying { reason, .. } = event {
            reasons.push(reason);
        }
    }
    (calls, run, reasons)
}

#[tokio::test]
async fn an_overload_inside_the_stream_is_retried_to_success() {
    for (model, overload, answer) in [
        (
            Model::openai_gpt_4o_mini(),
            json!({"error": {"code": "server_is_overloaded", "message": "PROVIDER TEXT"}}),
            json!({"choices": [{"delta": {"content": "recovered"}, "finish_reason": "stop"}]}),
        ),
        (
            Model::gemini("gemini-4-hydrogen", 8192, 1024),
            json!({"error": {"code": 503, "status": "UNAVAILABLE", "message": "PROVIDER TEXT"}}),
            // Feedback without a `blockReason` does not end the reply.
            json!({"promptFeedback": {"safetyRatings": []}, "candidates": [{"content": {"parts": [{"text": "recovered"}]}, "finishReason": "STOP"}]}),
        ),
    ] {
        let api = model.api.clone();
        let (calls, run, reasons) = run_replies(model, &[overload, answer]).await;
        let run = run.expect("an overload before any output is retried");
        assert_eq!(calls, 2, "{api}");
        assert!(
            matches!(run.messages.last(), Some(Message::Assistant(answer))
                if answer.content[0].as_text() == Some("recovered")),
            "{api}"
        );
        // The provider's own words stay out of the retry event.
        assert_eq!(reasons, ["server error"], "{api}");
    }
}

#[tokio::test]
async fn refused_content_inside_the_stream_is_sent_once() {
    for (model, refusal, text) in [
        (
            Model::gemini("gemini-4-hydrogen", 8192, 1024),
            json!({"promptFeedback": {"blockReason": "SAFETY"}}),
            "blockReason: SAFETY",
        ),
        (
            Model::codex("fixture", 8192, 1024),
            json!({"type": "response.failed", "response": {"error": {"code": "image_content_policy_violation", "message": "fixture"}}}),
            "image_content_policy_violation fixture",
        ),
        // The numeric code alone would be sent again.
        (
            Model::openai_gpt_4o_mini(),
            json!({"error": {"code": 502, "message": "fixture", "metadata": {"error_type": "content_policy_violation"}}}),
            "content_policy_violation",
        ),
    ] {
        let (calls, run, reasons) = run_replies(model, &[refusal]).await;
        let error = run.err().expect("refused content fails the turn");
        assert_eq!(calls, 1, "{error}");
        assert!(error.to_string().contains(text), "{error}");
        assert!(reasons.is_empty(), "{reasons:?}");
    }
}

/// A server that restarts closes connections without an answer. No request loop
/// sees that, with or without a hub, and finished rounds are worth the wait.
#[tokio::test]
async fn a_request_without_an_answer_is_sent_again_like_a_failed_connection() {
    use tokio::io::AsyncWriteExt;

    let hub = |content: Content, stop| {
        let event = done(vec![content], stop);
        format!("{}\n", serde_json::to_string(&event).unwrap())
    };
    let call = Content::ToolCall {
        id: "echo-1".into(),
        name: "echo".into(),
        arguments: json!({}),
        thought_signature: None,
    };
    let sse = |choice: Value| format!("data: {}\n\ndata: [DONE]\n\n", json!({"choices": [choice]}));
    for (api, first, last) in [
        (
            "ocean-hub",
            hub(call, StopReason::ToolUse),
            hub(Content::text("recovered"), StopReason::Stop),
        ),
        (
            "openai-completions",
            sse(
                json!({"delta": {"tool_calls": [{"index": 0, "id": "echo-1", "type": "function", "function": {"name": "echo", "arguments": "{}"}}]}, "finish_reason": "tool_calls"}),
            ),
            sse(json!({"delta": {"content": "recovered"}, "finish_reason": "stop"})),
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut cfg = turn_of(40);
        cfg.model = Model::openai_gpt_4o_mini();
        cfg.model.api = api.into();
        cfg.model.base_url = format!("http://{}", listener.local_addr().unwrap());
        cfg.stream_options.api_key = Some("synthetic-key".into());
        let tool = Arc::new(EchoTool::default());
        let cfg = cfg.with_tools(vec![tool.clone()]);
        let server = async {
            for reply in [Some(first), None, None, Some(last)] {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_request(&mut socket).await;
                if let Some(body) = reply {
                    socket.write_all(format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    ).as_bytes()).await.unwrap();
                }
                socket.shutdown().await.unwrap();
            }
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let turn =
            async { tokio::join!(ocean_runtime::run_agent(&cfg, user("hi"), Some(tx)), server) };
        let (run, ()) = tokio::time::timeout(Duration::from_secs(30), turn)
            .await
            .expect("the turn asks four times");
        let run = run.unwrap_or_else(|error| panic!("{api}: {error}"));
        assert!(
            matches!(run.messages.last(), Some(Message::Assistant(answer))
                if answer.content[0].as_text() == Some("recovered")),
            "{api}"
        );
        assert_eq!(tool.0.load(Ordering::SeqCst), 1, "{api}");
        let retries: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|event| match event {
                AgentEvent::ProviderRetrying {
                    reason, delay_ms, ..
                } => Some((reason, delay_ms)),
                _ => None,
            })
            .collect();
        let failed = |delay| ("connection failed".to_string(), delay);
        assert_eq!(retries, [failed(500), failed(1_000)], "{api}");
    }
}

#[derive(Clone, Copy)]
enum Interruption {
    Silence,
    Drop,
}

#[derive(Default)]
struct EchoTool(AtomicUsize);

#[async_trait]
impl AgentTool for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "Return a fixture result"
    }

    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }

    async fn execute(&self, _tool_call_id: &str, _args: Value) -> Result<AgentToolResult, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(AgentToolResult::text("tool completed"))
    }
}

struct TimedProvider {
    calls: AtomicUsize,
    interruption: Option<Interruption>,
}

#[async_trait]
impl Provider for TimedProvider {
    async fn stream(
        &self,
        _model: &Model,
        context: &Context,
        _options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let Some(interruption) = self.interruption else {
            let deltas = stream::iter(0..40).then(|_| async {
                tokio::time::sleep(Duration::from_secs(10)).await;
                Ok(text_delta("x"))
            });
            return Ok(Box::pin(deltas.chain(stream::iter([Ok(done(
                vec![Content::text("x".repeat(40))],
                StopReason::Stop,
            ))]))));
        };
        if call == 0 {
            return Ok(Box::pin(stream::iter([Ok(done(
                vec![Content::ToolCall {
                    id: "echo-1".into(),
                    name: "echo".into(),
                    arguments: json!({}),
                    thought_signature: None,
                }],
                StopReason::ToolUse,
            ))])));
        }
        assert!(matches!(
            context.messages.as_slice(),
            [Message::User { .. }, Message::Assistant(_), Message::ToolResult(result)]
                if result.tool_call_id == "echo-1"
                    && !result.is_error
                    && result.content[0].as_text() == Some("tool completed")
        ));
        let partial = stream::iter([Ok(text_delta("abandoned"))]);
        Ok(match (call, interruption) {
            (1, Interruption::Silence) => Box::pin(partial.chain(stream::pending())),
            (1, Interruption::Drop) => Box::pin(partial),
            _ => Box::pin(stream::iter([Ok(done(
                vec![Content::text("recovered")],
                StopReason::Stop,
            ))])),
        })
    }
}

#[tokio::test(start_paused = true)]
async fn active_stream_finishes_after_400_seconds() {
    let provider = Arc::new(TimedProvider {
        calls: AtomicUsize::new(0),
        interruption: None,
    });
    let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
        .with_provider(provider.clone());
    let started = tokio::time::Instant::now();
    let run = ocean_runtime::run_agent(&cfg, user("hi"), None)
        .await
        .expect("regular deltas keep the round alive");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert!(started.elapsed() >= Duration::from_secs(400));
    assert!(
        matches!(run.messages.last(), Some(Message::Assistant(answer))
        if answer.content[0].as_text() == Some("x".repeat(40).as_str()))
    );
}

#[tokio::test(start_paused = true)]
async fn unfinished_round_retries_once_with_completed_tool_result() {
    for (interruption, expected_reason) in [
        (Interruption::Silence, "provider idle stall"),
        (Interruption::Drop, "stream dropped"),
    ] {
        let provider = Arc::new(TimedProvider {
            calls: AtomicUsize::new(0),
            interruption: Some(interruption),
        });
        let tool = Arc::new(EchoTool::default());
        let cfg = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
            .with_tools(vec![tool.clone()])
            .with_provider(provider.clone());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let run = ocean_runtime::run_agent(&cfg, user("hi"), Some(tx))
            .await
            .expect("only the unfinished round should replay");
        assert_eq!(provider.calls.load(Ordering::SeqCst), 3);
        assert_eq!(tool.0.load(Ordering::SeqCst), 1);
        assert!(matches!(
            run.messages.as_slice(),
            [Message::User { .. }, Message::Assistant(_), Message::ToolResult(result), Message::Assistant(answer)]
                if result.tool_call_id == "echo-1"
                    && answer.content[0].as_text() == Some("recovered")
        ));
        let mut retries = vec![];
        while let Ok(event) = rx.try_recv() {
            if let AgentEvent::ProviderRetrying {
                reason,
                scope: RetryScope::Round,
                ..
            } = event
            {
                retries.push(reason);
            }
        }
        assert_eq!(retries, [expected_reason]);
    }
}

/// One reply of a [`Route`] to one request.
enum Reply {
    /// HTTP 429 with this body, and the seconds its headers state.
    Limited(&'static str, Option<u64>),
    /// Final for the account.
    Spent,
    Unreachable,
    Events(Vec<ocean_protocol::Result<AssistantMessageEvent>>),
}

fn slow_down(secs: Option<u64>) -> Reply {
    Reply::Limited("slow down", secs)
}

fn echo_call() -> Reply {
    let call = Content::ToolCall {
        id: "echo-1".into(),
        name: "echo".into(),
        arguments: json!({}),
        thought_signature: None,
    };
    Reply::Events(vec![Ok(done(vec![call], StopReason::ToolUse))])
}

fn answer() -> Reply {
    let text = vec![Content::text("recovered")];
    Reply::Events(vec![Ok(done(text, StopReason::Stop))])
}

/// A reply that shows `delta` and then fails with `error`.
fn broken_off(delta: AssistantMessageEvent, error: ProtocolError) -> Reply {
    Reply::Events(vec![Ok(delta), Err(error)])
}

fn dropped() -> ProtocolError {
    ProtocolError::StreamDropped("cut".into())
}

/// Answers each request with its next reply, behind the request loop that the
/// HTTP providers use.
struct Route(Mutex<VecDeque<Reply>>);

#[async_trait]
impl Provider for Route {
    async fn stream(
        &self,
        _model: &Model,
        _context: &Context,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        with_retry_observed(
            options.effective_retry_config(),
            options.cancel.as_ref(),
            options.retry_observer.as_ref(),
            |_| {
                let limit = |body: &str| ProtocolError::ProviderError {
                    status: 429,
                    body: body.into(),
                };
                let reply = self.0.lock().unwrap().pop_front();
                std::future::ready(match reply.expect("one request too many") {
                    Reply::Limited(body, secs) => Attempt::Retry {
                        error: limit(body),
                        retry_after: secs.map(Duration::from_secs),
                    },
                    Reply::Spent => Attempt::Fatal(limit("usage_limit_reached")),
                    Reply::Unreachable => {
                        let nowhere = reqwest::Client::new().get("nowhere").build();
                        Attempt::Retry {
                            error: nowhere.unwrap_err().into(),
                            retry_after: None,
                        }
                    }
                    Reply::Events(events) => Attempt::Ok(stream::iter(events).boxed()),
                })
            },
        )
        .await
    }
}

/// How a turn over a [`Route`] went.
struct Turn {
    run: ocean_runtime::Result<ocean_runtime::AgentRun>,
    /// The replies that no request asked for.
    left: usize,
    tool_runs: usize,
    /// Every announced wait, as "scope: reason, milliseconds".
    waits: Vec<String>,
    secs: u64,
}

impl Turn {
    /// The answer, after one run of the tool and as many requests as replies.
    fn answer(&self) -> &str {
        assert_eq!((self.left, self.tool_runs), (0, 1), "{:?}", self.waits);
        let run = self.run.as_ref().expect("the turn completes");
        match run.messages.last() {
            Some(Message::Assistant(answer)) => answer.content[0].as_text().unwrap(),
            last => panic!("{last:?}"),
        }
    }

    /// The error, after as many requests as replies.
    fn error(&self) -> &ocean_runtime::AgentError {
        assert_eq!(self.left, 0, "{:?}", self.waits);
        self.run.as_ref().err().expect("the turn fails")
    }
}

/// A turn of at most `max_turns` rounds, whose request loop makes three
/// attempts.
fn turn_of(max_turns: u32) -> AgentConfig {
    let mut cfg =
        AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test").with_max_turns(max_turns);
    cfg.stream_options.retry_config = Some(RetryConfig {
        max_attempts: 3,
        base_delay: Duration::from_millis(400),
        max_delay: Duration::from_secs(8),
    });
    cfg
}

/// Run a turn on these replies, and cancel it after `cancel_after`.
async fn take(cfg: AgentConfig, cancel_after: Option<Duration>, replies: Vec<Reply>) -> Turn {
    let route = Arc::new(Route(Mutex::new(replies.into())));
    let tool = Arc::new(EchoTool::default());
    let cancel = tokio_util::sync::CancellationToken::new();
    let mut cfg = cfg
        .with_tools(vec![tool.clone()])
        .with_provider(route.clone());
    cfg.stream_options.cancel = Some(cancel.clone());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let started = tokio::time::Instant::now();
    let turn = async {
        let run = ocean_runtime::run_agent(&cfg, user("hi"), Some(tx)).await;
        (run, started.elapsed().as_secs())
    };
    let stop = async {
        if let Some(after) = cancel_after {
            tokio::time::sleep(after).await;
            cancel.cancel();
        }
    };
    let ((run, secs), ()) = tokio::join!(turn, stop);
    let waits = std::iter::from_fn(|| rx.try_recv().ok()).filter_map(|event| match event {
        AgentEvent::ProviderRetrying {
            scope,
            reason,
            delay_ms,
            ..
        } => Some(format!("{}: {reason}, {delay_ms}", scope.as_str())),
        _ => None,
    });
    let left = route.0.lock().unwrap().len();
    Turn {
        run,
        left,
        tool_runs: tool.0.load(Ordering::SeqCst),
        waits: waits.collect(),
        secs,
    }
}

/// A limit that outlasts the request loop does not throw away a finished round:
/// the turn waits, asks once after each wait, and completes.
#[tokio::test(start_paused = true)]
async fn a_limit_after_a_finished_round_is_waited_out() {
    for max_turns in [40, 2] {
        let mut replies = vec![echo_call()];
        replies.extend((0..5).map(|_| slow_down(None)));
        replies.push(answer());
        let turn = take(turn_of(max_turns), None, replies).await;
        assert_eq!(turn.answer(), "recovered", "{max_turns}");
        assert_eq!(
            turn.waits,
            [
                "request: rate limited, 800",
                "request: rate limited, 1600",
                "round: rate limited, 30000",
                "round: rate limited, 60000",
                "round: rate limited, 60000",
            ],
            "{max_turns}"
        );
    }
}

/// The first round of a turn that has waited for its provider counts like a later one:
/// the network of a computer that wakes up may need a moment.
#[tokio::test(start_paused = true)]
async fn a_turn_that_goes_on_waits_out_an_outage_at_its_start() {
    let outage = || (0..4).map(|_| Reply::Unreachable).chain([answer()]);
    let mut goes_on = turn_of(40);
    goes_on.goes_on = true;
    let turn = take(goes_on, None, outage().collect()).await;
    assert!(turn.run.is_ok() && turn.left == 0, "{:?}", turn.waits);
    assert_eq!(
        turn.waits[2..],
        [
            "round: connection failed, 30000",
            "round: connection failed, 60000"
        ]
    );

    let turn = take(turn_of(40), None, outage().take(3).collect()).await;
    turn.error();
}

/// An outage usually cuts off a reply and then refuses every connection.
#[tokio::test(start_paused = true)]
async fn an_outage_after_a_finished_round_is_waited_out() {
    let mut replies = vec![echo_call(), broken_off(text_delta("partial "), dropped())];
    replies.extend((0..4).map(|_| Reply::Unreachable));
    replies.push(answer());
    let turn = take(turn_of(40), None, replies).await;
    assert_eq!(turn.answer(), "recovered");
    assert_eq!(
        turn.waits,
        [
            "round: stream dropped, 500",
            "request: connection failed, 800",
            "request: connection failed, 1600",
            "round: connection failed, 30000",
            "round: connection failed, 60000",
        ]
    );
}

/// Waiting lifts neither a spent quota nor Z.AI's fair-use restriction, and a
/// last round with finished work before it does not change that.
#[tokio::test(start_paused = true)]
async fn a_limit_that_waiting_does_not_lift_ends_the_turn() {
    const FAIR_USE: &str = r#"{"error":{"code":"1313"}}"#;
    for max_turns in [40, 2] {
        let turn = take(turn_of(max_turns), None, vec![echo_call(), Reply::Spent]).await;
        let error = turn.error().to_string();
        assert!(error.contains("usage_limit_reached"), "{error}");
        assert_eq!(turn.waits, [""; 0], "{max_turns}");

        let mut replies = vec![echo_call()];
        replies.extend((0..3).map(|_| Reply::Limited(FAIR_USE, None)));
        let turn = take(turn_of(max_turns), None, replies).await;
        let error = turn.error().to_string();
        assert!(error.contains("1313"), "{error}");
        assert_eq!(
            turn.waits,
            ["request: rate limited, 800", "request: rate limited, 1600"],
            "{max_turns}"
        );
    }
}

/// Blank text or thinking leaves a round its quick attempts. Any other takes them
/// away: the round is replayed once.
#[tokio::test(start_paused = true)]
async fn only_visible_output_costs_a_round_its_quick_attempts() {
    for shown in [text_delta, thinking_delta] {
        let fails_after = |output| broken_off(shown(output), transient_err());

        let replies = vec![
            echo_call(),
            fails_after(" \n"),
            fails_after(" \n"),
            answer(),
        ];
        let turn = take(turn_of(40), None, replies).await;
        assert_eq!(turn.answer(), "recovered");
        assert_eq!(
            turn.waits,
            ["round: server error, 500", "round: server error, 1000"]
        );

        let replies = vec![echo_call(), fails_after("partial"), fails_after("partial")];
        let turn = take(turn_of(40), None, replies).await;
        let error = turn.error().to_string();
        assert!(error.contains("overloaded"), "{error}");
        assert_eq!(turn.waits, ["round: server error, 500"]);
    }
}

/// A native client runs its own tools while it replies, so any output of it,
/// even a blank one, rules out a second run.
#[tokio::test(start_paused = true)]
async fn a_native_client_is_not_started_again_after_any_output() {
    for shown in [text_delta, thinking_delta] {
        let mut cfg = turn_of(40);
        cfg.model.api = "native-cli".into();
        let turn = take(cfg, None, vec![broken_off(shown(" "), dropped())]).await;
        let error = turn.error().to_string();
        assert!(error.contains("cut"), "{error}");
        assert_eq!(turn.waits, [""; 0]);
    }
}

/// Each run of a native client is a new process with retries of its own.
#[tokio::test(start_paused = true)]
async fn a_native_client_gets_no_long_wait() {
    let mut cfg = turn_of(40);
    cfg.model.api = "native-cli".into();
    let mut replies = vec![echo_call()];
    replies.extend((0..3).map(|_| slow_down(None)));
    let turn = take(cfg, None, replies).await;
    let error = turn.error().to_string();
    assert!(error.contains("slow down"), "{error}");
    assert_eq!(
        turn.waits,
        ["request: rate limited, 800", "request: rate limited, 1600"]
    );
}

#[tokio::test(start_paused = true)]
async fn stated_waits_are_obeyed_for_five_minutes_at_most() {
    let replies = vec![echo_call(), slow_down(Some(200)), slow_down(Some(200))];
    let turn = take(turn_of(40), None, replies).await;
    let error = turn.error().to_string();
    assert!(error.contains("slow down"), "{error}");
    assert_eq!(turn.waits, ["round: rate limited, 200000"]);
    assert_eq!(turn.secs, 200);
}

/// Nothing is lost when the first round fails, so failover gets its chance
/// after a minute at most.
#[tokio::test(start_paused = true)]
async fn a_limited_first_round_ends_after_a_minute_of_stated_waiting() {
    let replies = vec![slow_down(Some(60)), slow_down(Some(60))];
    let turn = take(turn_of(40), None, replies).await;
    assert!(
        matches!(turn.error(), ocean_runtime::AgentError::Provider(error)
            if error.is_retryable_availability()
                && error.failure().resets_in == Some(Duration::from_secs(60))),
        "{}",
        turn.error()
    );
    assert_eq!(turn.waits, ["request: rate limited, 60000"]);
    assert_eq!(turn.secs, 60);
}

#[tokio::test(start_paused = true)]
async fn a_cancel_ends_a_long_wait_at_once() {
    let replies = vec![echo_call(), slow_down(Some(100))];
    let turn = take(turn_of(40), Some(Duration::from_secs(10)), replies).await;
    assert!(matches!(turn.error(), ocean_runtime::AgentError::Cancelled));
    assert_eq!(turn.waits, ["round: rate limited, 100000"]);
    assert_eq!(turn.secs, 10);
}
