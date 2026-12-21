//! Quiescence timing against the real client and the silent `fake_lsp` binary.

use std::path::Path;
use std::time::Duration;

use ocean_lsp::client::LspClient;
use tokio::time::{timeout, Instant};

async fn start_client() -> LspClient {
    LspClient::start(
        "fake-lsp",
        env!("CARGO_BIN_EXE_fake_lsp"),
        &[],
        Path::new(env!("CARGO_MANIFEST_DIR")),
    )
    .await
    .expect("handshake with fake server")
}

#[tokio::test]
async fn silent_server_settles_after_grace_and_remains_responsive() {
    let client = start_client().await;
    let wait = Duration::from_secs(5);
    let prompt = Duration::from_secs(2);
    let started = Instant::now();

    timeout(prompt, client.wait_quiescent(wait))
        .await
        .expect("silent server should settle well before the five-second deadline");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(450),
        "returned in {elapsed:?}, before the roughly 500 ms grace period"
    );

    // Silence doesn't latch a readiness signal, so a repeat call may spend
    // another grace window, but it should still finish well before `wait`.
    timeout(prompt, client.wait_quiescent(wait))
        .await
        .expect("a second wait on the settled server should return promptly");

    client.shutdown().await;
}

#[tokio::test]
async fn short_deadline_wins_over_grace() {
    let client = start_client().await;
    let wait = Duration::from_millis(50);
    let started = Instant::now();

    // The client checks the deadline on a 200 ms poll tick. Allow for that
    // and scheduling slack, but not for the full 500 ms grace period.
    timeout(Duration::from_millis(450), client.wait_quiescent(wait))
        .await
        .expect("the short deadline should cut the grace period short");
    let elapsed = started.elapsed();
    assert!(elapsed >= wait, "returned in {elapsed:?}, before {wait:?}");

    client.shutdown().await;
}
