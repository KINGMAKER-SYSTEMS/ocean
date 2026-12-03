//! A factory invocation may not reissue a request whose delivery is uncertain.
use ocean_protocol::{stream_simple, Context, Message, Model, StreamOptions};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn probe(model: Model, status: u16, body: &'static str) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let server = tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1800);
        while let Ok(Ok((mut socket, _))) =
            tokio::time::timeout_at(deadline, listener.accept()).await
        {
            observed.fetch_add(1, Ordering::SeqCst);
            let mut buffer = [0u8; 8192];
            let _ = socket.read(&mut buffer).await;
            let reply = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    let options = StreamOptions {
        single_attempt: true,
        api_key: Some(format!("single-attempt-{}-{status}", model.api)),
        base_url: Some(format!("http://{address}")),
        reasoning: Some(ocean_protocol::ThinkingLevel::Medium),
        ..Default::default()
    };
    let context = Context {
        messages: vec![Message::user_text("fixture")],
        ..Default::default()
    };
    assert!(stream_simple(&model, &context, &options).await.is_err());
    server.await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1, "{} retried", model.api);
}

#[tokio::test]
async fn explicit_single_attempt_prevents_http_and_binding_retries() {
    let binding_rejection = r#"{"error":{"message":"The block is bound to a different conversation. Set prefix_mismatch_behavior to drop_block."}}"#;
    let requests = [
        (Model::anthropic_claude_sonnet_4_6(), 503, "{}"),
        (Model::openai_gpt_4o_mini(), 503, "{}"),
        (Model::gemini_2_0_flash(), 503, "{}"),
        (
            Model::openai_responses("fixture", "http://unused", 4096, 256),
            503,
            "{}",
        ),
        (Model::codex("fixture", 4096, 256), 503, "{}"),
        (Model::anthropic_claude_sonnet_5_5(), 400, binding_rejection),
    ];
    futures::future::join_all(
        requests
            .into_iter()
            .map(|(model, status, body)| probe(model, status, body)),
    )
    .await;
}

#[tokio::test]
async fn single_attempt_does_not_follow_a_post_preserving_redirect() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 8192];
        assert!(socket.read(&mut request).await.unwrap() > 0);
        let response = format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{address}/second\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        socket.write_all(response.as_bytes()).await.unwrap();
        tokio::time::timeout(Duration::from_millis(500), listener.accept())
            .await
            .is_err()
    });
    let options = StreamOptions {
        single_attempt: true,
        api_key: Some("synthetic".into()),
        base_url: Some(format!("http://{address}")),
        ..Default::default()
    };
    let _ = stream_simple(&Model::openai_gpt_4o_mini(), &Context::default(), &options).await;
    assert!(
        server.await.unwrap(),
        "single-attempt request followed redirect"
    );
}

#[tokio::test]
async fn explicit_response_limit_rejects_oversized_sse_before_decoding() {
    use futures::StreamExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 8192];
        assert!(socket.read(&mut request).await.unwrap() > 0);
        let body = format!("data: {{\"choices\":\"{}\"}}\n\n", "x".repeat(8192));
        let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    let options = StreamOptions {
        single_attempt: true,
        response_byte_limit: Some(1024),
        api_key: Some("synthetic".into()),
        base_url: Some(format!("http://{address}")),
        ..Default::default()
    };
    let stream = stream_simple(&Model::openai_gpt_4o_mini(), &Context::default(), &options)
        .await
        .unwrap();
    let events: Vec<_> = stream.collect().await;
    assert!(
        events.iter().any(|event| event.is_err()),
        "oversized SSE was accepted"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn explicit_response_limit_does_not_return_truncated_error_bodies() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 8192];
        assert!(socket.read(&mut request).await.unwrap() > 0);
        let body = format!("UNTRUSTED_BODY{}", "x".repeat(8192));
        let response = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    let options = StreamOptions {
        single_attempt: true,
        response_byte_limit: Some(1024),
        api_key: Some("synthetic".into()),
        base_url: Some(format!("http://{address}")),
        ..Default::default()
    };
    let error =
        match stream_simple(&Model::openai_gpt_4o_mini(), &Context::default(), &options).await {
            Ok(_) => panic!("expected provider error"),
            Err(error) => error,
        };
    let rendered = error.to_string();
    assert!(!rendered.contains("UNTRUSTED_BODY"));
    assert!(rendered.contains("provider error response unavailable"));
    server.await.unwrap();
}

#[tokio::test]
async fn explicit_redaction_withholds_http_error_body() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 8192];
        assert!(socket.read(&mut request).await.unwrap() > 0);
        let body = "PRIVATE_PROVIDER_ECHO";
        let reply = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(reply.as_bytes()).await.unwrap();
    });
    let options = StreamOptions {
        single_attempt: true,
        response_byte_limit: Some(1024),
        redact_provider_errors: true,
        api_key: Some("synthetic".into()),
        base_url: Some(format!("http://{address}")),
        ..Default::default()
    };
    let error =
        match stream_simple(&Model::openai_gpt_4o_mini(), &Context::default(), &options).await {
            Ok(_) => panic!("expected provider error"),
            Err(error) => error,
        }
        .to_string();
    assert!(error.contains("provider error response withheld"));
    assert!(!error.contains("PRIVATE_PROVIDER_ECHO"));
    server.await.unwrap();
}
