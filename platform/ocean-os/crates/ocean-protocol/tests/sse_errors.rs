//! Real HTTP body failures must remain transport errors, not malformed content,
//! an error sent inside a stream has the type of a refused request, and a
//! refused request is sent again after the wait its server states.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use ocean_protocol::retry::{RetryConfig, RetryObserver};
use ocean_protocol::{
    stream_simple, AssistantMessageEvent, Context, Error, FailureClass, Model, StreamOptions,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Answer one request with an SSE `body`, declared `missing` bytes longer than
/// it is.
async fn answer(listener: tokio::net::TcpListener, body: &[u8], missing: usize) {
    let head = "200 OK\r\nContent-Type: text/event-stream";
    respond(&listener, head, body, missing).await;
}

/// Answer one request with a status and headers, and a `body` declared
/// `missing` bytes longer than it is.
async fn respond(listener: &tokio::net::TcpListener, head: &str, body: &[u8], missing: usize) {
    let (mut socket, _) = listener.accept().await.unwrap();
    // Consume the full request before closing, avoiding a reset caused
    // by unread request data rather than the intended truncated body.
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
    let length = body.len() + missing;
    socket
        .write_all(
            format!("HTTP/1.1 {head}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    socket.write_all(body).await.unwrap();
    socket.shutdown().await.unwrap();
}

#[tokio::test]
async fn sse_transport_and_utf8_errors_keep_their_class_for_every_provider() {
    for model in [
        Model::anthropic_claude_sonnet_4_6(),
        Model::openai_gpt_4o_mini(),
        Model::codex("fixture", 8192, 1024),
        Model::gemini_2_0_flash(),
    ] {
        for transport in [true, false] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let body: &[u8] = if transport {
                b": keepalive\n\n"
            } else {
                b"data: \xff\n\n"
            };
            let server = answer(listener, body, if transport { 100 } else { 0 });
            let probe = async {
                let options = StreamOptions {
                    api_key: Some("synthetic-key".into()),
                    base_url: Some(format!("http://{address}")),
                    ..Default::default()
                };
                let mut stream = stream_simple(&model, &Context::default(), &options)
                    .await
                    .unwrap();
                let error = loop {
                    match stream.next().await.expect("stream must fail") {
                        Err(error) => break error,
                        Ok(_) => continue,
                    }
                };
                if transport {
                    assert!(matches!(error, Error::Http(_)), "{}: {error:?}", model.api);
                    assert!(error.is_retryable_availability());
                } else {
                    assert!(
                        matches!(error, Error::InvalidResponse(_)),
                        "{}: {error:?}",
                        model.api
                    );
                    assert!(!error.is_retryable_availability());
                }
                assert!(stream.next().await.is_none());
            };
            tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(server, probe);
            })
            .await
            .expect("local SSE fixture timed out");
        }
    }
}

#[tokio::test]
async fn every_provider_waits_as_long_as_a_refusal_states() {
    for model in [
        Model::anthropic_claude_sonnet_4_6(),
        Model::openai_gpt_4o_mini(),
        Model::codex("fixture", 8192, 1024),
        Model::gemini_2_0_flash(),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let delays = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&delays);
        let options = StreamOptions {
            api_key: Some("synthetic-key".into()),
            base_url: Some(format!("http://{}", listener.local_addr().unwrap())),
            // The back-off alone outlasts the test.
            retry_config: Some(RetryConfig {
                max_attempts: 2,
                base_delay: Duration::from_secs(60),
                max_delay: Duration::from_secs(60),
            }),
            retry_observer: Some(RetryObserver::new(move |notice| {
                seen.lock().unwrap().push(notice.delay_ms);
            })),
            ..Default::default()
        };
        let server = async {
            let refusal = "429 Too Many Requests\r\nRetry-After-Ms: 5";
            respond(&listener, refusal, b"slow down", 0).await;
            respond(&listener, "200 OK", b"", 0).await;
        };
        let probe = async { stream_simple(&model, &Context::default(), &options).await };
        let opened = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(server, probe).1.map(drop)
        })
        .await
        .expect("the stated wait is short");
        opened.unwrap_or_else(|error| panic!("{}: {error:?}", model.api));
        assert_eq!(*delays.lock().unwrap(), [5], "{}", model.api);
    }
}

/// Send `frames` as SSE events and return what the collector makes of them.
async fn collect(model: &Model, frames: &[Value]) -> Vec<Result<AssistantMessageEvent, Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = StreamOptions {
        api_key: Some("synthetic-key".into()),
        base_url: Some(format!("http://{}", listener.local_addr().unwrap())),
        ..Default::default()
    };
    let body: String = frames
        .iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .collect();
    let probe = async {
        stream_simple(model, &Context::default(), &options)
            .await
            .unwrap()
            .collect()
            .await
    };
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(answer(listener, body.as_bytes(), 0), probe).1
    })
    .await
    .expect("local SSE fixture timed out")
}

/// Send `frame` as the only SSE event and return how the stream ends: its
/// error, or the text of its final error event.
async fn end_of_stream(model: &Model, frame: &Value) -> Result<String, Error> {
    let events = collect(model, std::slice::from_ref(frame)).await;
    // Only the start may come before the failure, and nothing after it.
    assert_eq!(events.len(), 2, "{frame}: {events:?}");
    match events.into_iter().next_back().unwrap()? {
        AssistantMessageEvent::Error { error, .. } => Ok(error.error_message.unwrap()),
        event => panic!("{frame}: expected a failure, got {event:?}"),
    }
}

#[tokio::test]
async fn errors_inside_a_stream_have_the_type_of_a_refused_request() {
    use FailureClass::*;

    let chat = Model::openai_gpt_4o_mini();
    let codex = Model::codex("fixture", 8192, 1024);
    let gemini = Model::gemini_2_0_flash();
    let failed = |code: &str| json!({"type": "response.failed", "response": {"error": {"code": code, "message": "fixture"}}});
    let daily = json!([{
        "@type": "type.googleapis.com/google.rpc.QuotaFailure",
        "violations": [{"quotaId": "GenerateRequestsPerDayPerProjectPerModel-FreeTier"}],
    }]);
    for (model, frame, status, class) in [
        (
            &chat,
            json!({"error": {"code": 429, "message": "fixture"}, "choices": []}),
            429,
            RateLimited,
        ),
        (
            &chat,
            json!({"error": {"type": "overloaded_error", "message": "fixture"}}),
            529,
            Overloaded,
        ),
        (
            &chat,
            json!({"error": {"code": "1305", "message": "fixture"}}),
            503,
            Overloaded,
        ),
        (
            &chat,
            json!({"error": {"code": "insufficient_quota", "message": "fixture"}}),
            429,
            QuotaSpent,
        ),
        (&codex, failed("rate_limit_exceeded"), 429, RateLimited),
        (&codex, failed("server_is_overloaded"), 503, Overloaded),
        (&codex, failed("insufficient_quota"), 429, QuotaSpent),
        (&codex, failed("server_error"), 500, Overloaded),
        (&codex, failed("a_new_code"), 500, Overloaded),
        (
            &codex,
            json!({"type": "response.failed", "response": {"error": null}}),
            500,
            Overloaded,
        ),
        (
            &codex,
            json!({"type": "error", "code": "rate_limit_exceeded", "message": "fixture"}),
            429,
            RateLimited,
        ),
        (
            &codex,
            json!({"type": "error", "error": {"type": "usage_limit_reached", "message": "fixture"}}),
            429,
            QuotaSpent,
        ),
        (
            &codex,
            json!({"type": "response.error", "error": {"code": "slow_down", "message": "fixture"}}),
            429,
            RateLimited,
        ),
        // A frame that does not name its event.
        (
            &codex,
            json!({"error": {"code": "insufficient_quota", "message": "fixture"}}),
            429,
            QuotaSpent,
        ),
        (
            &gemini,
            json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "message": "fixture"}}),
            429,
            RateLimited,
        ),
        (
            &gemini,
            json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "details": daily}}),
            429,
            QuotaSpent,
        ),
        (
            &gemini,
            json!({"error": {"code": 503, "status": "UNAVAILABLE", "message": "fixture"}}),
            503,
            Overloaded,
        ),
    ] {
        let error = end_of_stream(model, &frame)
            .await
            .expect_err("a known failure is a typed error");
        assert_eq!(error.failure().class, class, "{frame}: {error:?}");
        let Error::ProviderError {
            status: actual,
            body,
        } = error
        else {
            panic!("{frame}: {error:?}");
        };
        assert_eq!(actual, status, "{frame}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert!(body.get("error").is_some(), "{frame}: {body}");
    }
}

/// A refusal of the content ends the turn with its own words, and nothing may
/// send it again.
#[tokio::test]
async fn refused_content_inside_a_stream_stays_final() {
    let chat = Model::openai_gpt_4o_mini();
    let codex = Model::codex("fixture", 8192, 1024);
    let gemini = Model::gemini_2_0_flash();
    for (model, frame, text) in [
        (
            &chat,
            json!({"error": {"type": "invalid_request_error", "code": "content_policy_violation", "message": "fixture"}}),
            "invalid_request_error: fixture (code: \"content_policy_violation\")",
        ),
        (
            &chat,
            json!({"error": {"type": "server_error", "code": "content_policy_violation", "message": "fixture"}}),
            "server_error: fixture (code: \"content_policy_violation\")",
        ),
        (
            &chat,
            json!({"error": {}, "choices": [{"delta": {}, "finish_reason": "error"}]}),
            "provider returned an in-stream error",
        ),
        (
            &chat,
            json!({"error": "the model stopped", "choices": []}),
            "the model stopped",
        ),
        (
            &gemini,
            json!({"promptFeedback": {"blockReason": "PROHIBITED_CONTENT"}, "usageMetadata": {"promptTokenCount": 4}}),
            "Gemini blocked the prompt (blockReason: PROHIBITED_CONTENT)",
        ),
        (
            &gemini,
            json!({"error": {"message": "fixture"}}),
            "Gemini stream error: fixture",
        ),
        (
            &gemini,
            json!({"error": "fixture"}),
            "Gemini stream error: fixture",
        ),
    ] {
        let end = end_of_stream(model, &frame).await;
        assert_eq!(end.expect("an error event"), text, "{frame}");
    }

    let failed = |error: Value| json!({"type": "response.failed", "response": {"error": error}});
    let mut refused: Vec<_> = [
        json!({"type": "error", "code": "a_new_code", "message": "fixture"}),
        json!({"type": "error", "error": {"type": "server_error", "code": "content_policy_violation", "message": "fixture"}}),
        json!({"type": "error", "error": "fixture"}),
    ]
    .map(|frame| (frame, "codex stream error: fixture".to_string()))
    .into();
    // The refusal is in the type, or has a broad type beside it.
    for (code, kind) in [
        ("server_error", "invalid_request_error"),
        ("a_new_code", "invalid_request_error"),
        ("invalid_prompt", "server_error"),
    ] {
        refused.push((
            failed(json!({"code": code, "type": kind, "message": "fixture"})),
            format!("codex response response.failed: {code} fixture"),
        ));
    }
    for code in [
        "invalid_prompt",
        "context_length_exceeded",
        "content_policy_violation",
        "cyber_policy",
        "bio_policy",
        "misalignment_policy_violation",
        "model_not_found",
        "data_residency_mismatch",
        "image_content_policy_violation",
        "invalid_image",
        "invalid_image_format",
        "invalid_base64_image",
        "invalid_image_url",
        "invalid_image_mode",
        "image_too_large",
        "image_too_small",
        "image_parse_error",
        "image_file_too_large",
        "unsupported_image_media_type",
        "empty_image_file",
        "failed_to_download_image",
        "image_file_not_found",
    ] {
        refused.push((
            failed(json!({"code": code, "message": "fixture"})),
            format!("codex response response.failed: {code} fixture"),
        ));
    }
    for (frame, text) in refused {
        let error = end_of_stream(&codex, &frame).await.expect_err("an error");
        assert!(!error.is_retryable_availability(), "{frame}: {error:?}");
        let Error::InvalidResponse(actual) = error else {
            panic!("{frame}: {error:?}");
        };
        assert_eq!(actual, text, "{frame}");
    }
}

/// A server can send the field of an error with nothing in it. The answer beside
/// it counts.
#[tokio::test]
async fn an_error_field_that_states_nothing_leaves_the_answer() {
    let chat = Model::openai_gpt_4o_mini();
    let gemini = Model::gemini_2_0_flash();
    let gemini_answer =
        json!([{"content": {"parts": [{"text": "answer"}]}, "finishReason": "STOP"}]);
    let mut cases = Vec::new();
    for error in [
        json!(null),
        json!(""),
        json!(false),
        json!(0),
        json!({}),
        json!({"message": null, "code": null}),
        json!({"message": "", "code": 0}),
    ] {
        cases.push((
            &chat,
            vec![
                json!({"choices": [{"delta": {"content": "answer"}, "finish_reason": "stop"}]}),
                json!({"choices": [], "error": error}),
            ],
        ));
        cases.push((
            &gemini,
            vec![json!({"candidates": gemini_answer, "error": error})],
        ));
    }
    for reason in [json!(null), json!(""), json!("BLOCK_REASON_UNSPECIFIED")] {
        cases.push((
            &gemini,
            vec![json!({"candidates": gemini_answer, "promptFeedback": {"blockReason": reason}})],
        ));
    }
    for (model, frames) in cases {
        let events = collect(model, &frames).await;
        let Some(Ok(AssistantMessageEvent::Done { message, .. })) = events.last() else {
            panic!("{frames:?}: {events:?}");
        };
        assert_eq!(message.content[0].as_text(), Some("answer"), "{frames:?}");
    }
}
