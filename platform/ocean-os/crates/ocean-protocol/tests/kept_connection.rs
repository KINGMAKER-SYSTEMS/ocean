//! Rounds that follow each other closely use one connection, on every wire. A
//! new one costs a handshake each round.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

use futures::StreamExt;
use ocean_protocol::{
    stream_simple, AssistantMessage, AssistantMessageEvent, Context, Model, StopReason,
    StreamOptions, Usage,
};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Answer each request on one connection with `reply`. The response ends a
/// little after its last event, as it does behind a proxy.
async fn serve(mut socket: tokio::net::TcpStream, reply: &str) {
    let mut request = Vec::new();
    loop {
        while !take_request(&mut request) {
            if socket.read_buf(&mut request).await.unwrap_or(0) == 0 {
                return;
            }
        }
        let start = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{reply}\r\n",
            reply.len()
        );
        socket.write_all(start.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        socket.write_all(b"0\r\n\r\n").await.unwrap();
    }
}

/// Remove one whole request from the front of `received`, if it is there.
fn take_request(received: &mut Vec<u8>) -> bool {
    let Some(end) = received.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&received[..end]).to_ascii_lowercase();
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map_or(0, |length| length.trim().parse().unwrap());
    let whole = received.len() >= end + 4 + length;
    if whole {
        received.drain(..end + 4 + length);
    }
    whole
}

fn sse(events: &[Value]) -> String {
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

#[tokio::test]
async fn the_next_round_uses_the_same_connection() {
    let chat = sse(&[json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]})]);
    let chat = format!("{chat}data: [DONE]\n\n");
    let responses = sse(&[
        json!({"type": "response.output_text.delta", "delta": "ok"}),
        json!({"type": "response.completed", "response": {}}),
    ]);
    let claude = sse(&[
        json!({"type": "message_start", "message": {"id": "m", "usage": {"input_tokens": 1}}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ]);
    let gemini = sse(&[
        json!({"candidates": [{"content": {"parts": [{"text": "ok"}]}, "finishReason": "STOP"}]}),
    ]);
    let done = AssistantMessageEvent::Done {
        reason: StopReason::Stop,
        message: AssistantMessage {
            content: Vec::new(),
            api: "openai-completions".into(),
            provider: "glm".into(),
            model: "glm-5.4".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            native_run: None,
            timestamp: 0,
        },
    };
    let hub = format!("{}\n", serde_json::to_string(&done).unwrap());
    let glm = Model::openai_compat("glm", "glm-5.4", "", 8192, 1024);
    for (model, reply) in [
        (glm.clone(), chat.clone()),
        (
            Model::openai_compat("ollama", "local", "", 8192, 1024),
            chat,
        ),
        (Model::codex("gpt", 8192, 1024), responses),
        (Model::claude("claude-sonnet-5-6", 8192, 1024), claude),
        (Model::gemini("gemini-4-hydrogen", 8192, 1024), gemini),
        (
            Model {
                api: "ocean-hub".into(),
                ..glm
            },
            hub,
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let options = StreamOptions {
            api_key: Some("synthetic-key".into()),
            base_url: Some(format!("http://{}", listener.local_addr().unwrap())),
            ..Default::default()
        };
        let connections = Arc::new(AtomicUsize::new(0));
        let accepted = connections.clone();
        let server = tokio::spawn(async move {
            let reply: Arc<str> = reply.into();
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                accepted.fetch_add(1, Ordering::SeqCst);
                let reply = reply.clone();
                tokio::spawn(async move { serve(socket, &reply).await });
            }
        });
        for _ in 0..3 {
            let mut stream = stream_simple(&model, &Context::default(), &options)
                .await
                .unwrap();
            loop {
                match stream.next().await {
                    Some(Ok(AssistantMessageEvent::Done { .. })) => break,
                    Some(Ok(_)) => {}
                    end => panic!("{} {}: {end:?}", model.provider, model.api),
                }
            }
            drop(stream);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(
            connections.load(Ordering::SeqCst),
            1,
            "{} {}",
            model.provider,
            model.api
        );
        server.abort();
    }
}
