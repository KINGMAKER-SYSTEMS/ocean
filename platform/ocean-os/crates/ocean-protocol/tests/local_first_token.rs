//! A local model's first token can take longer than the stall window (a long
//! prompt's prefill, or weights loading after the model slept), while a stream
//! that goes quiet after tokens started is still a real stall.
//!
//! The stub is one local server; no real model runs. Times are scaled: stall
//! window 1s, first-token window 5s, prefill 2s.

use futures::StreamExt;
use ocean_protocol::retry::RetryConfig;
use ocean_protocol::{
    AssistantMessageEvent, Context, Message, Model, OpenAiProvider, Provider, StreamOptions,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Copy, Debug)]
enum Shape {
    /// Nothing at all (no headers) until the prefill is done.
    SilentPrefill,
    /// Headers at once, then silence until the prefill is done.
    HeadersThenPrefill,
    /// Headers and an empty role-only chunk at once, then silence until the
    /// prefill is done (some servers open the stream this way).
    RoleThenPrefill,
    /// Two tokens, then silence well past the stall window.
    StallsMidStream,
    /// Two tokens and a `finish_reason` chunk, then silence past the stall
    /// window before `[DONE]`: the reply is already complete.
    FinishThenSlowDone,
    /// The first chunk is a tool call (id and name only), then its argument
    /// fragments, then `finish_reason: tool_calls`.
    ToolCallFirst,
    /// Reads the request and never answers (a hung server).
    NeverAnswers,
}

const HEAD: &str =
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
const TOKEN: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok \"}}]}\n\n";
const END: &str =
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

async fn read_request(socket: &mut tokio::net::TcpStream) -> bool {
    let mut request = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = match socket.read(&mut buf).await {
            Ok(0) | Err(_) => return false,
            Ok(n) => n,
        };
        request.extend_from_slice(&buf[..n]);
        if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
            let length = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while request.len() < end + 4 + length {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => return false,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            return true;
        }
    }
}

async fn server(listener: tokio::net::TcpListener, shape: Shape, received: Arc<AtomicUsize>) {
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let received = received.clone();
        tokio::spawn(async move {
            if !read_request(&mut socket).await {
                return;
            }
            received.fetch_add(1, Ordering::SeqCst);
            let prefill = Duration::from_secs(2);
            match shape {
                Shape::SilentPrefill => {
                    tokio::time::sleep(prefill).await;
                    let _ = socket.write_all(HEAD.as_bytes()).await;
                }
                Shape::HeadersThenPrefill => {
                    let _ = socket.write_all(HEAD.as_bytes()).await;
                    tokio::time::sleep(prefill).await;
                }
                Shape::RoleThenPrefill => {
                    let _ = socket.write_all(HEAD.as_bytes()).await;
                    let role = "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n\n";
                    let _ = socket.write_all(role.as_bytes()).await;
                    tokio::time::sleep(prefill).await;
                }
                Shape::StallsMidStream => {
                    let _ = socket.write_all(HEAD.as_bytes()).await;
                    let _ = socket.write_all(TOKEN.as_bytes()).await;
                    let _ = socket.write_all(TOKEN.as_bytes()).await;
                    tokio::time::sleep(Duration::from_secs(8)).await;
                }
                Shape::FinishThenSlowDone => {
                    let finish = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
                    for part in [HEAD, TOKEN, TOKEN, finish] {
                        let _ = socket.write_all(part.as_bytes()).await;
                    }
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    let _ = socket.write_all(b"data: [DONE]\n\n").await;
                    return;
                }
                Shape::ToolCallFirst => {
                    let _ = socket.write_all(HEAD.as_bytes()).await;
                    let open = "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"lookup\",\"arguments\":\"\"}}]}}]}\n\n";
                    let _ = socket.write_all(open.as_bytes()).await;
                    for fragment in ["{\\\"q\\\":", "\\\"x\\\"}"] {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        let chunk = format!("data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"function\":{{\"arguments\":\"{fragment}\"}}}}]}}}}]}}\n\n");
                        let _ = socket.write_all(chunk.as_bytes()).await;
                    }
                    let done = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n";
                    let _ = socket.write_all(done.as_bytes()).await;
                    return;
                }
                Shape::NeverAnswers => {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    return;
                }
            }
            for _ in 0..4 {
                let _ = socket.write_all(TOKEN.as_bytes()).await;
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
            let _ = socket.write_all(END.as_bytes()).await;
        });
    }
}

struct Outcome {
    replied: bool,
    requests: usize,
    elapsed: Duration,
    error: Option<String>,
}

async fn run(provider: &str, shape: Shape) -> Outcome {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let received = Arc::new(AtomicUsize::new(0));
    let task = tokio::spawn(server(listener, shape, received.clone()));
    let model = Model::openai_compat(
        provider,
        "neutral-fixture:1b",
        format!("http://{address}/v1"),
        8_192,
        512,
    );
    let options = StreamOptions {
        api_key: Some("local".into()),
        retry_config: Some(RetryConfig {
            max_attempts: 3,
            base_delay: Duration::from_millis(50),
            max_delay: Duration::from_millis(200),
        }),
        ..Default::default()
    };
    let context = Context {
        messages: vec![Message::user_text("Reply with the word ok.")],
        ..Default::default()
    };
    let start = Instant::now();
    let mut outcome = Outcome {
        replied: false,
        requests: 0,
        elapsed: Duration::ZERO,
        error: None,
    };
    let turn = async {
        match OpenAiProvider::new()
            .stream(&model, &context, &options)
            .await
        {
            Err(e) => outcome.error = Some(e.to_string()),
            Ok(mut stream) => {
                while let Some(event) = stream.next().await {
                    match event {
                        Ok(AssistantMessageEvent::Done { .. }) => outcome.replied = true,
                        Ok(AssistantMessageEvent::Error { .. }) => {
                            outcome.error = Some("stream error event".into())
                        }
                        Ok(_) => {}
                        Err(e) => outcome.error = Some(e.to_string()),
                    }
                }
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(20), turn)
        .await
        .expect("the turn ends within 20s");
    outcome.elapsed = start.elapsed();
    tokio::time::sleep(Duration::from_millis(200)).await;
    task.abort();
    outcome.requests = received.load(Ordering::SeqCst);
    outcome
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_local_first_token_is_waited_for_but_a_mid_stream_stall_is_not() {
    // Set before any client is built; this binary holds only this test.
    std::env::set_var("OCEAN_PROVIDER_STALL_SECS", "1");
    std::env::set_var("OCEAN_LOCAL_FIRST_TOKEN_SECS", "5");
    std::env::set_var(
        "OCEAN_LOCAL_GATE_DIR",
        std::env::temp_dir().join(format!("ocean-first-token-test-{}", std::process::id())),
    );

    let mut report = Vec::new();
    let mut failures = Vec::new();
    for provider in ["ollama", "openai-compatible"] {
        for shape in [
            Shape::SilentPrefill,
            Shape::HeadersThenPrefill,
            Shape::RoleThenPrefill,
        ] {
            let o = run(provider, shape).await;
            report.push(format!(
                "{provider} {shape:?}: replied={} requests={} ms={} error={:?}",
                o.replied,
                o.requests,
                o.elapsed.as_millis(),
                o.error
            ));
            if !(o.replied && o.requests == 1) {
                failures.push(format!("{provider} {shape:?} not waited for"));
            }
        }
        let o = run(provider, Shape::StallsMidStream).await;
        report.push(format!(
            "{provider} StallsMidStream: replied={} requests={} ms={} error={:?}",
            o.replied,
            o.requests,
            o.elapsed.as_millis(),
            o.error
        ));
        // A stall after tokens began must still end the turn, well before the
        // server's 8s silence would.
        if o.replied || o.error.is_none() || o.elapsed > Duration::from_secs(6) {
            failures.push(format!("{provider} mid-stream stall not caught"));
        }
        // finish_reason already arrived: a slow [DONE] must not turn a complete
        // reply into an error.
        // A tool call as the first chunk is progress like text.
        for shape in [Shape::FinishThenSlowDone, Shape::ToolCallFirst] {
            let o = run(provider, shape).await;
            report.push(format!(
                "{provider} {shape:?}: replied={} requests={} ms={} error={:?}",
                o.replied,
                o.requests,
                o.elapsed.as_millis(),
                o.error
            ));
            if !(o.replied && o.error.is_none() && o.requests == 1) {
                failures.push(format!("{provider} {shape:?} complete reply not delivered"));
            }
        }
        // A hung local server is given up on after one first-token window, not
        // re-sent and waited for again (the window is per turn, not per attempt).
        let o = run(provider, Shape::NeverAnswers).await;
        report.push(format!(
            "{provider} NeverAnswers: replied={} requests={} ms={} error={:?}",
            o.replied,
            o.requests,
            o.elapsed.as_millis(),
            o.error
        ));
        if o.replied || o.error.is_none() || o.requests != 1 || o.elapsed > Duration::from_secs(8) {
            failures.push(format!(
                "{provider} hung server re-sent or waited for again"
            ));
        }
    }
    // A cloud route keeps the plain stall window: a 2s silent prefill fails.
    let cloud = run("openai", Shape::SilentPrefill).await;
    report.push(format!(
        "openai SilentPrefill: replied={} requests={} ms={} error={:?}",
        cloud.replied,
        cloud.requests,
        cloud.elapsed.as_millis(),
        cloud.error
    ));
    if cloud.replied {
        failures.push("cloud route got the local first-token window".into());
    }

    let report = report.join("\n");
    println!("LOCAL_FIRST_TOKEN_REPORT\n{report}");
    if let Ok(path) = std::env::var("LOCAL_FIRST_TOKEN_REPORT") {
        std::fs::write(path, &report).unwrap();
    }
    let _ = std::fs::remove_dir_all(
        std::env::temp_dir().join(format!("ocean-first-token-test-{}", std::process::id())),
    );
    assert!(failures.is_empty(), "{failures:?}\n{report}");
}
