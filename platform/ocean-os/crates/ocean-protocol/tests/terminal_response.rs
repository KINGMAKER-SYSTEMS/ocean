//! Restricted single-attempt calls must not mistake a truncated stream for success.
use futures::StreamExt;
use ocean_protocol::{stream_simple, AssistantMessageEvent, Context, Model, StreamOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn probe(model: Model, body: &str, expected_done: bool) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body = body.to_owned();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 8192];
        let _ = socket.read(&mut request).await.unwrap();
        let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    let options = StreamOptions {
        single_attempt: true,
        require_terminal_response: true,
        api_key: Some("synthetic".into()),
        base_url: Some(format!("http://{addr}")),
        ..Default::default()
    };
    let stream = stream_simple(&model, &Context::default(), &options)
        .await
        .unwrap();
    let events: Vec<_> = stream.collect().await;
    assert_eq!(
        events
            .iter()
            .any(|e| matches!(e, Ok(AssistantMessageEvent::Done { .. }))),
        expected_done,
        "{}",
        model.api
    );
    if !expected_done {
        assert!(events.iter().any(Result::is_err), "{}", model.api);
    }
    server.await.unwrap();
}

#[tokio::test]
async fn rejects_eof_without_provider_terminal_markers() {
    let anthropic = Model::anthropic_claude_sonnet_4_6();
    let chat = Model::openai_gpt_4o_mini();
    let responses = Model::openai_responses("fixture", "http://unused", 4096, 256);
    let codex = Model::codex("fixture", 4096, 256);
    let missing = "data: {}\n\n";
    for model in [
        anthropic.clone(),
        chat.clone(),
        responses.clone(),
        codex.clone(),
    ] {
        probe(model, missing, false).await;
    }
    probe(
        anthropic.clone(),
        "data: {\"type\":\"message_stop\"}\n\n",
        false,
    )
    .await;
    probe(
        anthropic.clone(),
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
        false,
    )
    .await;
    probe(chat.clone(), "data: [DONE]\n\n", false).await;
    probe(
        chat.clone(),
        "data: {\"choices\":[{\"index\":0,\"finish_reason\":\"stop\"}]}\n\n",
        false,
    )
    .await;
    probe(anthropic, "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n", true).await;
    probe(
        chat,
        "data: {\"choices\":[{\"index\":0,\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
        true,
    )
    .await;
    for model in [responses, codex] {
        probe(
            model,
            "data: {\"type\":\"response.completed\",\"response\":{}}\n\n",
            true,
        )
        .await;
    }
}

#[tokio::test]
async fn google_terminal_verification_fails_closed() {
    let options = StreamOptions {
        require_terminal_response: true,
        api_key: Some("synthetic".into()),
        ..Default::default()
    };
    assert!(
        stream_simple(&Model::gemini_2_0_flash(), &Context::default(), &options)
            .await
            .is_err()
    );
}
