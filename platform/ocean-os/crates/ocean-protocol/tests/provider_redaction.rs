//! Per-call restricted diagnostics never return upstream SSE error contents.
use futures::StreamExt;
use ocean_protocol::{stream_simple, Context, Model, StreamOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn probe(model: Model, body: &'static str) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 8192];
        let _ = socket.read(&mut request).await.unwrap();
        let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    let options = StreamOptions {
        single_attempt: true,
        redact_provider_errors: true,
        api_key: Some("synthetic".into()),
        base_url: Some(format!("http://{addr}")),
        ..Default::default()
    };
    let stream = stream_simple(&model, &Context::default(), &options)
        .await
        .unwrap();
    let events: Vec<_> = stream.collect().await;
    let rendered = format!("{events:?}");
    assert!(
        rendered.contains("provider stream error withheld"),
        "{}: {rendered}",
        model.api
    );
    assert!(!rendered.contains("PRIVATE_PROVIDER_ECHO"), "{}", model.api);
    server.await.unwrap();
}

#[tokio::test]
async fn redacts_errors_from_each_restricted_stream() {
    probe(Model::anthropic_claude_sonnet_4_6(), "data: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_PROVIDER_ECHO\"}}\n\n").await;
    probe(Model::openai_gpt_4o_mini(), "data: {\"error\":{\"message\":\"PRIVATE_PROVIDER_ECHO\",\"type\":\"invalid_request_error\"}}\n\n").await;
    for model in [
        Model::openai_responses("fixture", "http://unused", 4096, 256),
        Model::codex("fixture", 4096, 256),
    ] {
        probe(model, "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"bad\",\"message\":\"PRIVATE_PROVIDER_ECHO\"}}}\n\n").await;
    }
}
