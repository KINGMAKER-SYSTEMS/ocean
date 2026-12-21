//! How local-model turns behave when several share one busy local server.
//!
//! The stub below behaves like a one-slot local server (llama.cpp with one
//! slot, Ollama with one runner): a request that arrives while the slot is
//! busy sends nothing at all until the slot frees, then pays a silent prefill
//! before tokens stream. No real model runs.
//!
//! One test binary, one test: the stall window comes from the process
//! environment when a client is built, so it is set once before any client.

use futures::StreamExt;
use ocean_protocol::retry::RetryConfig;
use ocean_protocol::{
    AssistantMessageEvent, Context, Message, Model, OpenAiProvider, Provider, StreamOptions,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const STALL_SECS: u64 = 1;
const PREFILL: Duration = Duration::from_millis(300);
const TOKENS: usize = 6;
const TOKEN_GAP: Duration = Duration::from_millis(60);

#[derive(Default)]
struct Counts {
    received: AtomicUsize,
    served: AtomicUsize,
    abandoned: AtomicUsize,
}

/// Read one HTTP request (headers plus Content-Length body).
async fn read_request(socket: &mut tokio::net::TcpStream) -> bool {
    let mut request = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let Ok(n) = socket.read(&mut buf).await else {
            return false;
        };
        if n == 0 {
            return false;
        }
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

/// True when the client has closed its side.
async fn peer_gone(socket: &mut tokio::net::TcpStream) -> bool {
    let mut probe = [0u8; 1];
    matches!(
        tokio::time::timeout(Duration::from_millis(5), socket.read(&mut probe)).await,
        Ok(Ok(0)) | Ok(Err(_))
    )
}

/// One-slot local server. `skip_abandoned`: a queued request whose client has
/// gone is dropped instead of run (servers differ; both are measured).
async fn one_slot_server(
    listener: tokio::net::TcpListener,
    counts: Arc<Counts>,
    skip_abandoned: bool,
) {
    let slot = Arc::new(tokio::sync::Semaphore::new(1));
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let slot = slot.clone();
        let counts = counts.clone();
        tokio::spawn(async move {
            if !read_request(&mut socket).await {
                return;
            }
            counts.received.fetch_add(1, Ordering::SeqCst);
            let _permit = slot.acquire_owned().await.unwrap();
            if skip_abandoned && peer_gone(&mut socket).await {
                counts.abandoned.fetch_add(1, Ordering::SeqCst);
                return;
            }
            // The slot is spent whether or not anyone is still listening.
            tokio::time::sleep(PREFILL).await;
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            let mut alive = socket.write_all(head.as_bytes()).await.is_ok();
            for _ in 0..TOKENS {
                let chunk =
                    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok \"}}]}\n\n";
                alive = alive && socket.write_all(chunk.as_bytes()).await.is_ok();
                tokio::time::sleep(TOKEN_GAP).await;
            }
            let end = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
            alive = alive && socket.write_all(end.as_bytes()).await.is_ok();
            if alive {
                counts.served.fetch_add(1, Ordering::SeqCst);
            } else {
                counts.abandoned.fetch_add(1, Ordering::SeqCst);
            }
        });
    }
}

#[derive(Debug)]
struct TurnResult {
    replied: bool,
    error: Option<String>,
    elapsed: Duration,
}

async fn run_turn(model: Model) -> TurnResult {
    let start = Instant::now();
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
    let mut result = TurnResult {
        replied: false,
        error: None,
        elapsed: Duration::ZERO,
    };
    match OpenAiProvider::new()
        .stream(&model, &context, &options)
        .await
    {
        Err(e) => result.error = Some(e.to_string()),
        Ok(mut stream) => {
            while let Some(event) = stream.next().await {
                match event {
                    Ok(AssistantMessageEvent::Done { .. }) => result.replied = true,
                    Ok(AssistantMessageEvent::Error { .. }) => {
                        result.error = Some("stream error event".into())
                    }
                    Ok(_) => {}
                    Err(e) => result.error = Some(e.to_string()),
                }
            }
        }
    }
    result.elapsed = start.elapsed();
    result
}

struct Scenario {
    provider: &'static str,
    skip_abandoned: bool,
    turns: usize,
}

struct Outcome {
    replies: usize,
    received: usize,
    served: usize,
    abandoned: usize,
    slowest: Duration,
    errors: Vec<String>,
}

async fn run(s: &Scenario) -> Outcome {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let counts = Arc::new(Counts::default());
    let server = tokio::spawn(one_slot_server(listener, counts.clone(), s.skip_abandoned));
    let model = Model::openai_compat(
        s.provider,
        "neutral-fixture:1b",
        format!("http://{address}/v1"),
        8_192,
        512,
    );
    let turns = (0..s.turns).map(|_| run_turn(model.clone()));
    let results = tokio::time::timeout(Duration::from_secs(30), futures::future::join_all(turns))
        .await
        .expect("every turn ends (reply or error) within 30s");
    // Let abandoned server work finish so counts are final.
    tokio::time::sleep(Duration::from_secs(3)).await;
    server.abort();
    Outcome {
        replies: results.iter().filter(|r| r.replied).count(),
        received: counts.received.load(Ordering::SeqCst),
        served: counts.served.load(Ordering::SeqCst),
        abandoned: counts.abandoned.load(Ordering::SeqCst),
        slowest: results.iter().map(|r| r.elapsed).max().unwrap(),
        errors: results.iter().filter_map(|r| r.error.clone()).collect(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_turns_sharing_a_one_slot_server() {
    // Set before any client is built; this binary holds only this test.
    std::env::set_var("OCEAN_PROVIDER_STALL_SECS", STALL_SECS.to_string());
    // A private gate directory: never the host's real one.
    let gate_dir =
        std::env::temp_dir().join(format!("ocean-contention-test-{}", std::process::id()));
    std::env::set_var("OCEAN_LOCAL_GATE_DIR", &gate_dir);

    let scenarios = [
        Scenario {
            provider: "ollama",
            skip_abandoned: false,
            turns: 1,
        },
        Scenario {
            provider: "ollama",
            skip_abandoned: false,
            turns: 3,
        },
        Scenario {
            provider: "ollama",
            skip_abandoned: true,
            turns: 3,
        },
        Scenario {
            provider: "llama-cpp",
            skip_abandoned: false,
            turns: 3,
        },
        Scenario {
            provider: "mesh",
            skip_abandoned: false,
            turns: 3,
        },
        Scenario {
            provider: "ollama",
            skip_abandoned: false,
            turns: 5,
        },
        Scenario {
            provider: "mesh",
            skip_abandoned: false,
            turns: 5,
        },
        Scenario {
            provider: "openai-compatible",
            skip_abandoned: false,
            turns: 5,
        },
    ];
    let mut report = Vec::new();
    let mut failures = Vec::new();
    for s in &scenarios {
        let o = run(s).await;
        // Every turn replies, and a queued request is never sent twice.
        if o.replies != s.turns || o.received != s.turns || o.abandoned != 0 {
            failures.push(format!("{} x{}", s.provider, s.turns));
        }
        report.push(format!(
            "provider={} skip_abandoned={} turns={} replies={} requests_received={} served={} abandoned={} slowest_ms={} errors={:?}",
            s.provider, s.skip_abandoned, s.turns, o.replies, o.received, o.served,
            o.abandoned, o.slowest.as_millis(), o.errors
        ));
    }
    let report = report.join("\n");
    println!("LOCAL_CONTENTION_REPORT\n{report}");
    if let Ok(path) = std::env::var("LOCAL_CONTENTION_REPORT") {
        std::fs::write(path, &report).unwrap();
    }
    let _ = std::fs::remove_dir_all(&gate_dir);
    assert!(
        failures.is_empty(),
        "contention failures: {failures:?}\n{report}"
    );
}
