//! In-loop round retry tests.
//!
//! Provider round timing and replay through the runtime's normal entry point.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::{stream, StreamExt};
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
// 2 — A round that already streamed text is NOT retried: the partial reached
// the user; replaying would duplicate it. The turn fails with the error.
// ===========================================================================
#[tokio::test]
async fn partially_streamed_round_is_not_retried() {
    let provider = Arc::new(FlakyProvider {
        calls: AtomicUsize::new(0),
        fail_first: 1,
        pre_error_events: vec![text_delta("partial ")],
        error_is_transient: true,
    });
    let cfg = config(provider.clone());

    let err = ocean_runtime::run_agent(&cfg, user("hi"), None)
        .await
        .err()
        .expect("a partially-streamed round must fail, not silently retry");
    assert!(
        format!("{err}").contains("overloaded"),
        "the transient error must surface, got: {err}"
    );
    assert_eq!(
        provider.call_count(),
        1,
        "a dirty round must not be re-attempted"
    );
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
        "exactly MAX_ROUND_ATTEMPTS provider calls, then give up"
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
        assert_eq!(reasons, ["provider error"], "{api}");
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
