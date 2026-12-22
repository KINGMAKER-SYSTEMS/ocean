//! Real HTTP body failures must remain transport errors, not malformed content,
//! and an error sent inside a stream has the type of a refused request.
use futures::StreamExt;
use ocean_protocol::{
    stream_simple, AssistantMessageEvent, Context, Error, FailureClass, Model, StreamOptions,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Answer one request with an SSE `body`, declared `missing` bytes longer than
/// it is.
async fn answer(listener: tokio::net::TcpListener, body: &[u8], missing: usize) {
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
    socket.write_all(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
    ).as_bytes()).await.unwrap();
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
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(server, probe);
            })
            .await
            .expect("local SSE fixture timed out");
        }
    }
}

/// Send `frame` as the only SSE event and return how the stream ends: its
/// error, or the text of its final error event.
async fn end_of_stream(model: &Model, frame: &Value) -> Result<String, Error> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = StreamOptions {
        api_key: Some("synthetic-key".into()),
        base_url: Some(format!("http://{}", listener.local_addr().unwrap())),
        ..Default::default()
    };
    let body = format!("data: {frame}\n\n");
    let probe = async {
        let events: Vec<_> = stream_simple(model, &Context::default(), &options)
            .await
            .unwrap()
            .collect()
            .await;
        // Only the start may come before the failure, and nothing after it.
        assert_eq!(events.len(), 2, "{frame}: {events:?}");
        match events.into_iter().next_back().unwrap()? {
            AssistantMessageEvent::Error { error, .. } => Ok(error.error_message.unwrap()),
            event => panic!("{frame}: expected a failure, got {event:?}"),
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(answer(listener, body.as_bytes(), 0), probe).1
    })
    .await
    .expect("local SSE fixture timed out")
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
    ] {
        let end = end_of_stream(model, &frame).await;
        assert_eq!(end.expect("an error event"), text, "{frame}");
    }

    let mut refused = vec![(
        json!({"type": "error", "code": "a_new_code", "message": "fixture"}),
        "codex stream error: fixture".to_string(),
    )];
    for code in [
        "invalid_prompt",
        "context_length_exceeded",
        "content_policy_violation",
        "cyber_policy",
        "bio_policy",
        "misalignment_policy_violation",
        "model_not_found",
    ] {
        refused.push((
            json!({"type": "response.failed", "response": {"error": {"code": code, "message": "fixture"}}}),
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
