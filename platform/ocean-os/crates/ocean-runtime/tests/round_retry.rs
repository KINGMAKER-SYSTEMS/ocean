//! In-loop round retry tests.
//!
//! The provider layer retries the *initial request*; the agent loop adds a
//! bounded retry for streams that fail transiently mid-flight. A clean round
//! (nothing emitted yet) is retried up to the budget; a round that already
//! streamed text is replayed once from the transcript (#833), its partial
//! output voided by the `ProviderRetrying` announcement. These tests script a
//! provider that fails with a transport-shaped error on the first call(s) and
//! assert:
//!
//! 1. a clean-round transient failure is retried and the turn succeeds,
//! 2. a round that already streamed text is replayed exactly once,
//! 3. a non-transient error (provider `Error` frame) is NOT retried,
//! 4. the retry budget is bounded — persistent failure still fails the turn.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream;
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context,
    Error as ProtocolError, Message, Model, Provider, StopReason, StreamOptions, Usage,
};
use ocean_runtime::types::{AgentConfig, AgentEvent};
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
// 2 — A round that already streamed text is replayed once (#833): the partial
// is discarded and the announcement tells clients to drop it. A second drop
// fails the turn, naming the dropped stream.
// ===========================================================================
#[tokio::test]
async fn partially_streamed_round_is_replayed_once() {
    let provider = Arc::new(FlakyProvider {
        calls: AtomicUsize::new(0),
        fail_first: 1,
        pre_error_events: vec![text_delta("partial ")],
        error_is_transient: true,
    });
    let cfg = config(provider.clone());

    let run = ocean_runtime::run_agent(&cfg, user("hi"), None)
        .await
        .expect("the replayed round completes the turn");
    assert_eq!(provider.call_count(), 2, "exactly one replay");
    assert!(matches!(run.messages.last(), Some(Message::Assistant(a))
        if a.content == vec![Content::text("recovered")]));
}

#[tokio::test]
async fn partially_streamed_round_dropping_twice_fails_as_dropped() {
    let provider = Arc::new(FlakyProvider {
        calls: AtomicUsize::new(0),
        fail_first: 2,
        pre_error_events: vec![text_delta("partial ")],
        error_is_transient: true,
    });
    let cfg = config(provider.clone());

    let err = ocean_runtime::run_agent(&cfg, user("hi"), None)
        .await
        .err()
        .expect("a second mid-reply drop must fail the turn");
    let msg = format!("{err}");
    assert!(
        msg.contains("dropped mid-reply") && msg.contains("overloaded"),
        "the error must name the dropped stream and its cause, got: {msg}"
    );
    assert_eq!(provider.call_count(), 2, "only one mid-reply replay");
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

/// Exercise the actual HTTP/SSE collector rather than substituting a 5xx for
/// reqwest's body error. A drop after visible text is replayed once (#833).
async fn socket_drop_round(partial: bool) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = calls.clone();
    let server = async move {
        for attempt in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            server_calls.fetch_add(1, Ordering::SeqCst);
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
        let run = ocean_runtime::run_agent(&cfg, user("hi"), Some(tx))
            .await
            .expect("a transport drop must be retried");
        assert!(matches!(run.messages.last(), Some(Message::Assistant(a))
            if a.content.iter().find_map(|c| c.as_text()) == Some("recovered")));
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
            AgentEvent::ProviderRetrying { .. } => retries += 1,
            _ => {}
        }
    }
    assert_eq!(
        text,
        if partial {
            "partialrecovered"
        } else {
            "recovered"
        }
    );
    assert_eq!(retries, 1);
}

#[tokio::test]
async fn clean_round_socket_drop_is_retried() {
    socket_drop_round(false).await;
}

#[tokio::test]
async fn partially_streamed_socket_drop_is_replayed_once() {
    socket_drop_round(true).await;
}
