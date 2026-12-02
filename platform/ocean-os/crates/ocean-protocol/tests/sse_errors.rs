//! Real HTTP body failures must remain transport errors, not malformed content.
use futures::StreamExt;
use ocean_protocol::{stream_simple, Context, Error, Model, StreamOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
            let server = async move {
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
                let body: &[u8] = if transport {
                    b": keepalive\n\n"
                } else {
                    b"data: \xff\n\n"
                };
                let length = body.len() + if transport { 100 } else { 0 };
                socket.write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                ).as_bytes()).await.unwrap();
                socket.write_all(body).await.unwrap();
                socket.shutdown().await.unwrap();
            };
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
