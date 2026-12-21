//! Several daemon processes sharing one local model server.
//!
//! On a host that runs one daemon per seat, seats on the same model reach the
//! same one-slot server from different processes, where a per-process gate
//! cannot see the others. The parent test here starts a one-slot stub server
//! and spawns this test binary again as separate child processes, each running
//! one turn. No real model runs.

use futures::StreamExt;
use ocean_protocol::retry::RetryConfig;
use ocean_protocol::{
    AssistantMessageEvent, Context, Message, Model, OpenAiProvider, Provider, StreamOptions,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CHILD_URL: &str = "LOCAL_CONTENTION_CHILD_URL";
const CHILD_MODEL: &str = "LOCAL_CONTENTION_CHILD_MODEL";
const PROCESSES: usize = 4;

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

/// One-slot server: queued requests get no bytes; each job is a silent
/// 300ms prefill then six tokens 60ms apart. Abandoned jobs still run.
/// `peak` records the most requests the server held at once (running or
/// queued): 1 means the turns took turns.
async fn one_slot_server(
    listener: tokio::net::TcpListener,
    received: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
) {
    let slot = Arc::new(tokio::sync::Semaphore::new(1));
    let inflight = Arc::new(AtomicUsize::new(0));
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let slot = slot.clone();
        let received = received.clone();
        let (peak, inflight) = (peak.clone(), inflight.clone());
        tokio::spawn(async move {
            if !read_request(&mut socket).await {
                return;
            }
            received.fetch_add(1, Ordering::SeqCst);
            let now = inflight.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            let _permit = slot.acquire_owned().await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            let _ = socket.write_all(head.as_bytes()).await;
            for _ in 0..6 {
                let chunk =
                    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok \"}}]}\n\n";
                let _ = socket.write_all(chunk.as_bytes()).await;
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
            let end = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
            let _ = socket.write_all(end.as_bytes()).await;
            inflight.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// The child side: one turn against the parent's server. Passes trivially
/// when run on its own (no parent URL).
#[tokio::test]
async fn child_turn() {
    let Ok(base_url) = std::env::var(CHILD_URL) else {
        return;
    };
    let model = Model::openai_compat(
        "openai-compatible",
        &std::env::var(CHILD_MODEL).unwrap_or_else(|_| "neutral-fixture:1b".into()),
        base_url,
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
    let mut replied = false;
    let mut error = None;
    match OpenAiProvider::new()
        .stream(&model, &context, &options)
        .await
    {
        Err(e) => error = Some(e.to_string()),
        Ok(mut stream) => {
            while let Some(event) = stream.next().await {
                match event {
                    Ok(AssistantMessageEvent::Done { .. }) => replied = true,
                    Ok(_) => {}
                    Err(e) => error = Some(e.to_string()),
                }
            }
        }
    }
    assert!(replied, "child turn got no reply: {error:?}");
}

/// Start `PROCESSES` child turns against a one-slot stub server and return
/// (turns that replied, requests the server received, most requests it held
/// at once). `per_child` gives each child its extra environment.
async fn run_children(
    per_child: impl Fn(usize) -> Vec<(&'static str, String)>,
) -> (usize, usize, usize) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let received = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let server = tokio::spawn(one_slot_server(listener, received.clone(), peak.clone()));
    let gate_dir = std::env::temp_dir().join(format!(
        "ocean-gate-test-{}-{}",
        std::process::id(),
        address.port()
    ));
    let exe = std::env::current_exe().unwrap();
    let url = format!("http://{address}/v1");
    let children: Vec<_> = (0..PROCESSES)
        .map(|i| {
            let mut command = tokio::process::Command::new(&exe);
            command
                .args(["--exact", "child_turn", "--quiet", "--test-threads=1"])
                .env(CHILD_URL, &url)
                .env("OCEAN_PROVIDER_STALL_SECS", "1")
                .env("OCEAN_LOCAL_GATE_DIR", &gate_dir)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                // A failed or timed-out parent never leaves children behind.
                .kill_on_drop(true);
            for (key, value) in per_child(i) {
                command.env(key, value.replace("{url}", &url));
            }
            command.spawn().unwrap()
        })
        .collect();
    let mut replied = 0;
    for mut child in children {
        let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
            .await
            .expect("every child turn ends within 30s")
            .unwrap();
        replied += usize::from(status.success());
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    server.abort();
    let _ = std::fs::remove_dir_all(&gate_dir);
    (
        replied,
        received.load(Ordering::SeqCst),
        peak.load(Ordering::SeqCst),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daemons_in_separate_processes_share_one_local_server() {
    if std::env::var(CHILD_URL).is_ok() {
        return;
    }
    let (replied, sent, peak) = run_children(|_| Vec::new()).await;
    let report =
        format!("processes={PROCESSES} replied={replied} requests_received={sent} peak={peak}");
    println!("LOCAL_CONTENTION_PROCESSES {report}");
    if let Ok(path) = std::env::var("LOCAL_CONTENTION_REPORT") {
        std::fs::write(path, &report).unwrap();
    }
    assert_eq!((replied, sent, peak), (PROCESSES, PROCESSES, 1), "{report}");
}

/// Different models on one single-slot server: each model has its own queue,
/// so only a server-wide cap keeps them from piling onto the server at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_cap_serialises_different_models_across_processes() {
    if std::env::var(CHILD_URL).is_ok() {
        return;
    }
    let (replied, sent, peak) = run_children(|i| {
        vec![
            (CHILD_MODEL, format!("neutral-fixture-{i}:1b")),
            ("OCEAN_LOCAL_SERVER", "{url}=stub".to_string()),
            ("OCEAN_LOCAL_SERVER_PARALLEL", "stub=1".to_string()),
        ]
    })
    .await;
    let report =
        format!("models={PROCESSES} cap=1 replied={replied} requests_received={sent} peak={peak}");
    println!("LOCAL_CONTENTION_SERVER_CAP {report}");
    assert_eq!((replied, sent, peak), (PROCESSES, PROCESSES, 1), "{report}");
}
