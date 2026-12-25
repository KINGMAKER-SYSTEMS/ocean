//! End-to-end: the real `LspClient` against the in-repo `fake_lsp` server
//! binary (spawned via `CARGO_BIN_EXE_fake_lsp` — no rust-analyzer needed).

use std::path::PathBuf;
use std::time::Duration;

use ocean_lsp::client::LspClient;
use serde_json::json;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ocean-lsp-e2e-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn start_client(root: &std::path::Path) -> LspClient {
    let bin = env!("CARGO_BIN_EXE_fake_lsp");
    LspClient::start("fake-lsp", bin, &[], root)
        .await
        .expect("handshake with fake server")
}

#[tokio::test]
async fn handshake_open_and_diagnostics_flow() {
    let root = scratch("diag-café #100%");
    // Keep reserved-character coverage without Windows-invalid filename characters.
    let file = root.join("中文 #100%20.rs");
    std::fs::write(&file, "BUG here\nok\n").unwrap();

    let client = start_client(&root).await;
    client.ensure_open(&file).await.unwrap();
    let diags = client
        .wait_for_diagnostics(&file, Duration::from_secs(5))
        .await;
    assert_eq!(diags.len(), 1, "one diagnostic for the BUG marker");
    assert_eq!(diags[0].severity, "error");
    assert!(diags[0].message.contains("BUG"));

    // Fix the file, re-sync (didChange), diagnostics clear.
    std::fs::write(&file, "clean now\n").unwrap();
    client.ensure_open(&file).await.unwrap();
    let diags = client
        .wait_for_diagnostics(&file, Duration::from_secs(5))
        .await;
    assert!(diags.is_empty(), "fixed file publishes empty diagnostics");

    // Introduce an error again: the cached empty publish must not win either.
    std::fs::write(&file, "BUG again\n").unwrap();
    client.ensure_open(&file).await.unwrap();
    let diags = client
        .wait_for_diagnostics(&file, Duration::from_secs(5))
        .await;
    assert_eq!(
        diags.len(),
        1,
        "new errors appear on the first post-edit wait"
    );

    // A publish that arrives before wait_for_diagnostics starts is still fresh.
    client.ensure_open(&file).await.unwrap();
    // The synchronous fake server processes the change and publish before hover.
    client
        .request("textDocument/hover", json!({}))
        .await
        .unwrap();
    assert_eq!(
        client
            .wait_for_diagnostics(&file, Duration::ZERO)
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn diagnostics_timeout_falls_back_to_cache() {
    let root = scratch("diag-timeout");
    let file = root.join("lib.rs");
    std::fs::write(&file, "BUG\n").unwrap();
    let client = start_client(&root).await;
    client.ensure_open(&file).await.unwrap();
    assert_eq!(
        client
            .wait_for_diagnostics(&file, Duration::from_secs(5))
            .await
            .len(),
        1
    );

    std::fs::write(&file, "NO_PUBLISH\n").unwrap();
    client.ensure_open(&file).await.unwrap();
    let wait = Duration::from_millis(100);
    let started = tokio::time::Instant::now();
    let diags = client.wait_for_diagnostics(&file, wait).await;
    assert!(
        started.elapsed() >= wait,
        "cached result must wait for timeout"
    );
    assert_eq!(diags.len(), 1, "timeout retains the last known diagnostics");

    // No cached publish at all: didOpen also waits, then returns empty.
    let unopened = root.join("other.rs");
    std::fs::write(&unopened, "NO_PUBLISH\n").unwrap();
    client.ensure_open(&unopened).await.unwrap();
    let started = tokio::time::Instant::now();
    assert!(client
        .wait_for_diagnostics(&unopened, wait)
        .await
        .is_empty());
    assert!(started.elapsed() >= wait);
}

#[tokio::test]
async fn requests_multiplex_and_answer() {
    let root = scratch("req");
    let file = root.join("lib.rs");
    std::fs::write(&file, "fn foo() {}\n").unwrap();

    let client = start_client(&root).await;
    client.ensure_open(&file).await.unwrap();
    let uri = ocean_lsp::client::uri_for(&file);

    // Two concurrent requests — the multiplexed IO task answers both.
    let hover = client.request(
        "textDocument/hover",
        json!({ "textDocument": { "uri": uri }, "position": { "line": 0, "character": 3 } }),
    );
    let defn = client.request(
        "textDocument/definition",
        json!({ "textDocument": { "uri": uri }, "position": { "line": 0, "character": 3 } }),
    );
    let (hover, defn) = tokio::join!(hover, defn);
    let hover = hover.expect("hover answers");
    assert_eq!(hover["contents"]["value"], "hover at 0:3");
    let defn = defn.expect("definition answers");
    assert_eq!(defn["range"]["start"]["line"], 0);
}

/// Real-world smoke against rust-analyzer (present on dev boxes; `#[ignore]`d
/// so CI without RA stays fast — run with `cargo test -p ocean-lsp -- --ignored`).
/// Drives the full LspTool surface the way a model would: hover a symbol,
/// find its definition, then read diagnostics for a file with a real error.
#[tokio::test]
#[ignore]
async fn real_rust_analyzer_smoke() {
    use ocean_lsp::servers::binary_on_path;
    use ocean_lsp::LspTool;
    use ocean_runtime::types::AgentTool;

    if !binary_on_path("rust-analyzer") {
        eprintln!("rust-analyzer not on PATH; skipping");
        return;
    }
    let root = scratch("ra");
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn add(a: u64, b: u64) -> u64 { a + b }\npub fn broken() -> u64 { missing_fn() }\n",
    )
    .unwrap();

    let tool = LspTool::new(root.clone(), Some("smoke".into()));
    // The loop asks for permission before each call.
    let call = async |id: &str, args: serde_json::Value| {
        tool.permission_for(&args);
        tool.execute(id, args).await
    };

    // status: rust-analyzer detected for this root.
    let status = call("1", json!({ "action": "status" })).await.unwrap();
    let status_text = status.content[0].as_text().unwrap();
    assert!(status_text.contains("rust-analyzer"), "{status_text}");

    // hover the `add` symbol (RA needs a beat to index even a tiny crate; the
    // client's 30s request deadline covers it).
    let hover = call(
        "2",
        json!({ "action": "hover", "file": "src/lib.rs", "line": 1, "symbol": "add" }),
    )
    .await
    .unwrap();
    let hover_text = hover.content[0].as_text().unwrap();
    assert!(
        hover_text.contains("fn add"),
        "hover should show the signature, got: {hover_text}"
    );

    // definition of the `missing_fn` callsite's neighbour `broken` resolves.
    let defn = call(
        "3",
        json!({ "action": "definition", "file": "src/lib.rs", "line": 2, "symbol": "broken" }),
    )
    .await
    .unwrap();
    let defn_text = defn.content[0].as_text().unwrap();
    assert!(defn_text.contains("lib.rs:2"), "definition: {defn_text}");

    // diagnostics: the missing_fn error surfaces.
    let mut found = String::new();
    for _ in 0..10 {
        let diags = call(
            "4",
            json!({ "action": "diagnostics", "file": "src/lib.rs", "all": true }),
        )
        .await
        .unwrap();
        found = diags.content[0].as_text().unwrap().to_string();
        if found.contains("missing_fn") || found.contains("cannot find") {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    assert!(
        found.contains("missing_fn") || found.contains("cannot find"),
        "diagnostics should flag the unresolved call, got: {found}"
    );
    let reload = call("5", json!({ "action": "reload" })).await.unwrap();
    assert!(reload.content[0]
        .as_text()
        .unwrap()
        .contains("closed 1 server(s)"));
    let status = call("6", json!({ "action": "status" })).await.unwrap();
    assert!(status.content[0].as_text().unwrap().contains("not running"));
    let hover = call(
        "7",
        json!({
            "action": "hover", "file": "src/lib.rs", "line": 1, "symbol": "add"
        }),
    )
    .await
    .unwrap();
    assert!(hover.content[0].as_text().unwrap().contains("fn add"));
    call("8", json!({ "action": "reload" })).await.unwrap();
}

/// The same for what the server changes: an import, the formatting and a file's name.
#[tokio::test]
#[ignore]
async fn real_rust_analyzer_changes() {
    use ocean_lsp::servers::binary_on_path;
    use ocean_lsp::LspTool;
    use ocean_runtime::types::AgentTool;

    if !binary_on_path("rust-analyzer") {
        eprintln!("rust-analyzer not on PATH; skipping");
        return;
    }
    let root = scratch("ra-changes").canonicalize().unwrap();
    let package = "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    std::fs::write(root.join("Cargo.toml"), package).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let write = |name: &str, text: &str| std::fs::write(root.join(name), text).unwrap();
    let read = |name: &str| std::fs::read_to_string(root.join(name)).unwrap();
    write("src/lib.rs", "mod old;\npub use old::one;\n");
    write(
        "src/old.rs",
        "pub fn one()   -> HashMap<u8, u8> {\n    HashMap::new()\n}\n",
    );
    let tool = LspTool::new(root.clone(), Some("changes".into()));
    let call = async |args: serde_json::Value| {
        tool.permission_for(&args);
        let answer = tool.execute("id", args).await.unwrap();
        let text = answer.content[0].as_text().unwrap().to_owned();
        eprintln!("{text}\n");
        text
    };
    // The number of the change with this title.
    let number = |list: &str, title: &str| -> u32 {
        let mut lines = list.lines();
        let line = lines.find(|line| line.ends_with(title));
        let (number, _) = line.expect(title).split_once(". ").unwrap();
        number.parse().unwrap()
    };

    let place = json!({
        "action": "fixes", "file": "src/old.rs", "line": 1, "symbol": "HashMap"
    });
    let list = call(place).await;
    let import = number(&list, "Import `std::collections::HashMap`");
    call(json!({ "action": "apply", "file": "src/old.rs", "number": import })).await;
    assert!(read("src/old.rs").starts_with("use std::collections::HashMap;\n"));

    let list = call(json!({ "action": "fixes", "file": "src/old.rs" })).await;
    let format = number(&list, "Format the file");
    call(json!({ "action": "apply", "file": "src/old.rs", "number": format })).await;
    assert!(read("src/old.rs").contains("pub fn one() -> HashMap"));

    let args = json!({
        "action": "rename_file", "file": "src/old.rs", "new_file": "src/new.rs", "apply": true
    });
    call(args).await;
    assert_eq!(read("src/lib.rs"), "mod new;\npub use new::one;\n");
    assert!(root.join("src/new.rs").exists() && !root.join("src/old.rs").exists());
    call(json!({ "action": "reload" })).await;
}

// Process assertions use kill -0 without sending a signal. Keep these fixtures
// Unix-only rather than depending on a platform-specific process library.
#[cfg(unix)]
mod lifecycle {
    use super::*;

    async fn assert_stopped(receipt: &std::path::Path) {
        let log = std::fs::read_to_string(receipt).unwrap();
        let pid = log.lines().next().unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let alive = std::process::Command::new("kill")
                    .args(["-0", pid])
                    .stderr(std::process::Stdio::null())
                    .status()
                    .unwrap()
                    .success();
                if !alive {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("language server must exit and be reaped");
    }

    async fn start(mode: &str, tag: &str) -> (anyhow::Result<LspClient>, PathBuf) {
        let root = scratch(tag);
        let receipt = root.join("lifecycle");
        let result = LspClient::start(
            "fake-lsp",
            env!("CARGO_BIN_EXE_fake_lsp"),
            &[mode.into(), receipt.to_str().unwrap().into()],
            &root,
        )
        .await;
        (result, receipt)
    }

    #[tokio::test]
    async fn drop_kills_server() {
        let (client, receipt) = start("normal", "drop").await;
        drop(client.unwrap());
        assert_stopped(&receipt).await;
    }

    #[tokio::test]
    async fn failed_initialize_kills_server() {
        let (result, receipt) = start("reject", "reject").await;
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("initialize rejected"));
        assert_stopped(&receipt).await;
    }

    #[tokio::test]
    async fn timed_out_initialize_kills_server() {
        let (result, receipt) = start("hang", "timeout").await;
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("did not answer initialize"));
        assert_stopped(&receipt).await;
    }

    #[tokio::test]
    async fn cancelled_initialize_kills_server() {
        let root = scratch("cancel");
        let receipt = root.join("lifecycle");
        let task_root = root.clone();
        let task_receipt = receipt.clone();
        let task = tokio::spawn(async move {
            LspClient::start(
                "fake-lsp",
                env!("CARGO_BIN_EXE_fake_lsp"),
                &["hang".into(), task_receipt.to_str().unwrap().into()],
                &task_root,
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !receipt.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        task.abort();
        assert!(matches!(task.await, Err(error) if error.is_cancelled()));
        assert_stopped(&receipt).await;
    }

    #[tokio::test]
    async fn shutdown_sends_protocol_sequence_even_with_shared_client() {
        let (client, receipt) = start("normal", "shutdown").await;
        let client = std::sync::Arc::new(client.unwrap());
        let retained = client.clone();
        client.shutdown().await;
        assert_stopped(&receipt).await;
        let log = std::fs::read_to_string(receipt).unwrap();
        assert!(log.ends_with("shutdown\nexit\n"), "{log}");
        assert!(tokio::time::timeout(
            Duration::from_millis(100),
            retained.request("textDocument/hover", json!({}))
        )
        .await
        .expect("stopped clients reject requests immediately")
        .is_err());
    }

    #[tokio::test]
    async fn shutdown_kills_unresponsive_server() {
        let (client, receipt) = start("stubborn", "stubborn").await;
        let client = client.unwrap();
        tokio::time::timeout(Duration::from_secs(5), client.shutdown())
            .await
            .unwrap();
        assert_stopped(&receipt).await;
    }
    async fn wait_for_shutdown(receipt: &std::path::Path) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !std::fs::read_to_string(receipt)
                .unwrap()
                .contains("shutdown")
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    async fn terminal_reader_stops_retained_client(mode: &str) {
        let (client, receipt) = start(mode, mode).await;
        let client = client.unwrap();
        let result = client.request("fixture/terminal", json!({})).await;
        assert!(result.is_err());
        let rejected = tokio::time::timeout(
            Duration::from_millis(100),
            client.request("textDocument/hover", json!({})),
        )
        .await
        .expect("terminal clients reject without waiting for a reader");
        assert!(rejected.unwrap_err().contains("stopped"));
        assert!(client.notify("initialized", json!({})).is_err());
        let stopped = tokio::time::timeout(Duration::from_secs(1), assert_stopped(&receipt)).await;
        // Release the retained handle before asserting so a red test cleans up.
        drop(client);
        assert!(
            stopped.is_ok(),
            "terminal reader must stop the retained server"
        );
        assert_stopped(&receipt).await;
    }

    #[tokio::test]
    async fn eof_stops_retained_client() {
        terminal_reader_stops_retained_client("eof").await;
    }

    #[tokio::test]
    async fn malformed_frame_stops_retained_client() {
        terminal_reader_stops_retained_client("malformed").await;
    }

    #[tokio::test]
    async fn cancelled_shutdown_stops_retained_client() {
        let (client, receipt) = start("stubborn", "cancel-shutdown").await;
        let retained = std::sync::Arc::new(client.unwrap());
        let task_client = retained.clone();
        let task = tokio::spawn(async move { task_client.shutdown().await });
        wait_for_shutdown(&receipt).await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let stopped = tokio::time::timeout(Duration::from_secs(1), assert_stopped(&receipt)).await;
        drop(retained);
        assert!(
            stopped.is_ok(),
            "cancelled shutdown must stop a retained client"
        );
        assert_stopped(&receipt).await;
    }

    #[tokio::test]
    async fn cancelled_reload_batch_stops_all_retained_clients() {
        let (first, first_receipt) = start("stubborn", "cancel-reload-first").await;
        let (second, second_receipt) = start("normal", "cancel-reload-second").await;
        let first = std::sync::Arc::new(first.unwrap());
        let second = std::sync::Arc::new(second.unwrap());
        let removed = vec![first.clone(), second.clone()];
        // Exercise the same removed-client cleanup helper used by reload.
        let task = tokio::spawn(LspClient::shutdown_all(removed));
        wait_for_shutdown(&first_receipt).await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let first_stopped =
            tokio::time::timeout(Duration::from_secs(1), assert_stopped(&first_receipt)).await;
        let second_stopped =
            tokio::time::timeout(Duration::from_secs(1), assert_stopped(&second_receipt)).await;
        drop(first);
        drop(second);
        assert!(first_stopped.is_ok(), "current reload client must stop");
        assert!(
            second_stopped.is_ok(),
            "not-yet-visited reload client must stop"
        );
        assert_stopped(&first_receipt).await;
        assert_stopped(&second_receipt).await;
    }
}
