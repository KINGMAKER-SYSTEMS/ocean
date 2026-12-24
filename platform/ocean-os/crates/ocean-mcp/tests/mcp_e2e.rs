//! End-to-end test of the MCP client against a real child process (the
//! `fake_server` test binary). Exercises the full path: spawn → initialize →
//! tools/list → tools/call, plus the provider's namespacing and the
//! non-fatal-failure behaviour for a bad command.
//!
//! Also covers the streamable-HTTP transport (OCEAN-166) end-to-end against a
//! mock HTTP MCP server, proving an `http`-typed config actually yields tools.

use std::num::NonZeroU32;
use std::sync::Arc;

use ocean_mcp::{McpClient, McpProvider, McpServerConfig, McpTransportKind, StdioTransport};
use ocean_protocol::Content;
use ocean_runtime::capability::{
    CapabilityProvider, CapabilityRegistry, ProviderHealth, SessionContext, SharedTool,
};
use ocean_runtime::BuiltinProvider;
use serde_json::json;
use std::time::Duration;

fn fake_server_path() -> String {
    env!("CARGO_BIN_EXE_fake_server").to_string()
}

fn server_cfg() -> McpServerConfig {
    McpServerConfig {
        name: "fake".into(),
        transport: McpTransportKind::Stdio,
        command: Some(fake_server_path()),
        args: vec![],
        env: vec![],
        timeout_secs: None,
        enabled: true,
    }
}

#[tokio::test]
async fn connects_lists_and_namespaces_tools() {
    let provider = McpProvider::connect(&server_cfg(), |_| None, Duration::from_secs(10))
        .await
        .expect("connect should succeed (config is valid)");

    assert_eq!(provider.health().await, ProviderHealth::Ready);

    let tools = provider.tools(&SessionContext::default()).await;
    let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
    assert!(
        names.contains(&"mcp__fake__echo"),
        "echo tool should be namespaced, got {names:?}"
    );
    assert!(names.contains(&"mcp__fake__boom"));

    // The namespaced tool keeps the server's description and schema.
    let echo = tools
        .iter()
        .find(|t| t.name() == "mcp__fake__echo")
        .unwrap();
    assert_eq!(echo.description(), "Echo the message argument back");
    assert_eq!(echo.parameters()["type"], "object");
    // MCP tools require permission by default.
    assert!(echo.requires_permission());
}

#[tokio::test]
async fn calls_a_tool_and_gets_result() {
    let provider = McpProvider::connect(&server_cfg(), |_| None, Duration::from_secs(10))
        .await
        .unwrap();
    let tools = provider.tools(&SessionContext::default()).await;
    let echo = tools
        .iter()
        .find(|t| t.name() == "mcp__fake__echo")
        .unwrap();

    let out = echo
        .execute("call-1", json!({ "message": "hi there" }))
        .await
        .expect("echo should succeed");
    let text = out.content.iter().find_map(|c| c.as_text()).unwrap_or("");
    assert_eq!(text, "echo: hi there");
}

#[tokio::test]
async fn tool_execution_error_surfaces_as_err() {
    let provider = McpProvider::connect(&server_cfg(), |_| None, Duration::from_secs(10))
        .await
        .unwrap();
    let tools = provider.tools(&SessionContext::default()).await;
    let boom = tools
        .iter()
        .find(|t| t.name() == "mcp__fake__boom")
        .unwrap();

    let err = boom.execute("call-2", json!({})).await.unwrap_err();
    assert!(err.contains("kaboom"), "isError result becomes Err: {err}");
}

#[tokio::test]
async fn bad_command_is_non_fatal_and_contributes_no_tools() {
    let mut cfg = server_cfg();
    cfg.command = Some("this-binary-does-not-exist-ocean".into());

    // connect must NOT error for a server-side/spawn failure.
    let provider = McpProvider::connect(&cfg, |_| None, Duration::from_secs(5))
        .await
        .expect("a broken server must not fail the whole connect");
    assert_eq!(provider.health().await, ProviderHealth::Unavailable);
    assert!(provider.tools(&SessionContext::default()).await.is_empty());
}

#[tokio::test]
async fn image_result_reaches_caller_as_image_content() {
    // OCEAN-48: an MCP `image` result block must arrive as Content::Image, not a
    // dropped placeholder.
    let provider = McpProvider::connect(&server_cfg(), |_| None, Duration::from_secs(10))
        .await
        .unwrap();
    let tools = provider.tools(&SessionContext::default()).await;
    let shot = tools
        .iter()
        .find(|t| t.name() == "mcp__fake__shot")
        .expect("shot tool present");

    let out = shot.execute("call-shot", json!({})).await.unwrap();
    // Text caption preserved...
    assert!(out
        .content
        .iter()
        .any(|c| c.as_text() == Some("here is a screenshot")));
    // ...and the image is real, not a placeholder string.
    let img = out
        .content
        .iter()
        .find(|c| matches!(c, Content::Image { .. }))
        .expect("image content present");
    if let Content::Image { data, mime_type } = img {
        assert_eq!(data, "aGVsbG8=");
        assert_eq!(mime_type, "image/png");
    }
}

#[tokio::test]
async fn list_changed_refreshes_cached_tools() {
    // OCEAN-32: after a tools/list_changed notification, the provider's cached
    // tool snapshot must pick up the server's new tool via background re-fetch.
    let provider = McpProvider::connect(&server_cfg(), |_| None, Duration::from_secs(10))
        .await
        .unwrap();

    let before = provider.tools(&SessionContext::default()).await;
    assert!(
        !before.iter().any(|t| t.name() == "mcp__fake__grown"),
        "grown tool should not exist before list_changed"
    );

    // Calling `grow` makes the server emit notifications/tools/list_changed; the
    // client observes it in its request loop and signals the watcher, which
    // re-fetches and swaps the cache.
    let grow = before
        .iter()
        .find(|t| t.name() == "mcp__fake__grow")
        .expect("grow tool present");
    grow.execute("call-grow", json!({})).await.unwrap();

    // The refresh happens on a background task; poll briefly for the swap.
    let mut found = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let now = provider.tools(&SessionContext::default()).await;
        if now.iter().any(|t| t.name() == "mcp__fake__grown") {
            found = true;
            break;
        }
    }
    assert!(
        found,
        "cached tool list should include `grown` after list_changed refresh"
    );
}

#[tokio::test]
async fn list_changed_refresh_retries_then_updates_when_relist_is_flaky() {
    // OCEAN-175: when the re-fetch after a tools/list_changed briefly errors, the
    // watcher must retry with bounded backoff and STILL end up with a fresh
    // snapshot — not get stranded on the stale tool table. `grow_flaky` announces
    // the change but fails the next two `tools/list` calls before succeeding.
    let provider = McpProvider::connect(&server_cfg(), |_| None, Duration::from_secs(10))
        .await
        .unwrap();

    let before = provider.tools(&SessionContext::default()).await;
    assert!(
        !before.iter().any(|t| t.name() == "mcp__fake__grown"),
        "grown tool should not exist before list_changed"
    );

    let grow_flaky = before
        .iter()
        .find(|t| t.name() == "mcp__fake__grow_flaky")
        .expect("grow_flaky tool present");
    grow_flaky
        .execute("call-grow-flaky", json!({}))
        .await
        .unwrap();

    // First two re-list attempts fail; the watcher backs off (~200ms + ~400ms)
    // and the third succeeds. Poll generously past that window.
    let mut found = false;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let now = provider.tools(&SessionContext::default()).await;
        if now.iter().any(|t| t.name() == "mcp__fake__grown") {
            found = true;
            break;
        }
    }
    assert!(
        found,
        "cached tool list should include `grown` after the watcher retries the flaky re-list"
    );
}

#[tokio::test]
async fn registry_merges_builtins_with_live_mcp_server() {
    // The real payoff: built-ins + a live MCP server, flattened through the
    // same registry, with MCP tools namespaced and built-ins intact.
    let mcp = McpProvider::connect(&server_cfg(), |_| None, Duration::from_secs(10))
        .await
        .unwrap();
    let registry = CapabilityRegistry::new(vec![Arc::new(BuiltinProvider::new()), Arc::new(mcp)]);

    let tools = registry.tools_for_session(&SessionContext::default()).await;
    let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();

    // Built-ins present.
    assert!(names.contains(&"bash"));
    assert!(names.contains(&"read"));
    // MCP tools present and namespaced.
    assert!(names.contains(&"mcp__fake__echo"));
    // Unique names (the dispatch-map invariant).
    let mut sorted: Vec<&str> = names.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), names.len());
}

async fn fake_tool(cfg: &McpServerConfig, name: &str) -> SharedTool {
    let provider = McpProvider::connect(cfg, |_| None, Duration::from_secs(10))
        .await
        .unwrap();
    let tools = provider.tools(&SessionContext::default()).await;
    let name = format!("mcp__fake__{name}");
    tools.into_iter().find(|tool| tool.name() == name).unwrap()
}

async fn text_of(tool: &SharedTool) -> String {
    let result = tool.execute("call", json!({})).await.unwrap();
    let text: Vec<_> = result.content.iter().filter_map(|c| c.as_text()).collect();
    text.join("\n")
}

#[tokio::test]
async fn a_server_question_under_our_id_is_refused_and_named_in_the_result() {
    // The question carries the id of our own call. Taken for its answer, the
    // call would end as an empty success.
    let text = text_of(&fake_tool(&server_cfg(), "ask").await).await;
    assert!(text.contains("-32601"), "the server got a refusal: {text}");
    assert!(
        text.contains("the server asked Ocean for `elicitation/create`"),
        "the model learns of it: {text}"
    );
}

#[tokio::test]
async fn a_ping_from_the_server_is_answered_and_not_mentioned() {
    assert_eq!(
        text_of(&fake_tool(&server_cfg(), "ping_back").await).await,
        "{}"
    );
}

#[tokio::test]
async fn structured_data_and_files_reach_the_caller() {
    let structured = fake_tool(&server_cfg(), "structured").await;
    assert_eq!(text_of(&structured).await, r#"{"answer":42}"#);

    let clip = fake_tool(&server_cfg(), "clip").await;
    let result = clip.execute("call", json!({})).await.unwrap();
    assert_eq!(result.files.len(), 1);
    assert_eq!(result.files[0].bytes, [0, 255]);
    assert_eq!(result.files[0].mime_type, "audio/wav");
}

#[tokio::test]
async fn the_server_hears_of_a_call_that_was_stopped_or_ran_out_of_time() {
    let mut cfg = server_cfg();
    cfg.timeout_secs = NonZeroU32::new(1);
    let provider = McpProvider::connect(&cfg, |_| None, Duration::from_secs(10))
        .await
        .unwrap();
    let tools = provider.tools(&SessionContext::default()).await;
    let find = |name: &str| tools.iter().find(|tool| tool.name() == name).unwrap();
    let hang = find("mcp__fake__hang");
    assert!(hang.execute_timeout(&json!({})) > Duration::from_secs(1));

    // Stop drops the call.
    let stopped = hang.execute("stopped", json!({}));
    assert!(tokio::time::timeout(Duration::from_millis(200), stopped)
        .await
        .is_err());
    // The server's own limit.
    let error = hang.execute("late", json!({})).await.unwrap_err();
    assert!(error.contains("timed out"), "{error}");

    let cancelled = find("mcp__fake__cancelled");
    let requests: serde_json::Value = serde_json::from_str(&text_of(cancelled).await).unwrap();
    // 1 and 2 were the handshake and the tool list.
    assert_eq!(requests, json!({ "requests": [3, 4] }));
}

#[tokio::test]
async fn an_older_server_works_and_an_unknown_version_is_refused_by_name() {
    let mut cfg = server_cfg();
    cfg.args = vec!["2024-11-05".into()];
    let structured = fake_tool(&cfg, "structured").await;
    assert!(text_of(&structured).await.contains("42"));

    let transport = StdioTransport::spawn(&fake_server_path(), &["1999-01-01".into()], &[]);
    let client = McpClient::new(Box::new(transport.unwrap()));
    let error = format!("{:#}", client.initialize("test").await.unwrap_err());
    assert!(error.contains("`1999-01-01`"), "{error}");
    assert!(error.contains("2025-06-18, 2025-03-26"), "{error}");
}

/// OCEAN-166: an `http`-transport server must actually contribute its tools, not
/// silently yield none. This drives `McpProvider::connect` against a mock
/// streamable-HTTP MCP server (a raw TCP listener replying with `application/json`
/// JSON-RPC) and asserts the provider comes up `Ready` with namespaced tools.
#[tokio::test]
async fn http_transport_provider_yields_tools() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = match sock.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let parsed: serde_json::Value =
                    serde_json::from_str(body.trim()).unwrap_or(serde_json::Value::Null);
                let method = parsed.get("method").and_then(|m| m.as_str()).unwrap_or("");
                let id = parsed.get("id").cloned();

                // Notification → 202, no body. `Connection: close` is load-bearing:
                // this mock serves exactly one request per accepted socket, so it
                // must tell the client not to pool/reuse this connection. Without it,
                // reqwest keeps the (server-closed) socket in its keep-alive pool and,
                // under the parallel test suite, reuses it for the next handshake
                // request — racing the server's FIN. That POST then fails, folds into
                // the provider's non-fatal path, and the provider comes up
                // `Unavailable` with zero tools ("silently toolless"). Forcing a fresh
                // connection per request makes the handshake deterministic.
                if id.is_none() {
                    let _ = sock
                        .write_all(
                            b"HTTP/1.1 202 Accepted\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                        )
                        .await;
                    return;
                }

                let result = match method {
                    "initialize" => json!({
                        "protocolVersion": "2025-06-18",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "mock-http", "version": "0.0.0" }
                    }),
                    "tools/list" => json!({
                        "tools": [{
                            "name": "ping",
                            "description": "ping over http",
                            "inputSchema": { "type": "object" }
                        }]
                    }),
                    _ => json!({}),
                };
                let payload = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
                // `Connection: close` — see the note on the 202 branch above. One
                // request per socket means we must opt out of keep-alive so the
                // client opens a fresh connection for each handshake step instead of
                // reusing a server-closed one under parallel load.
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let cfg = McpServerConfig {
        name: "remote".into(),
        transport: McpTransportKind::Http,
        command: Some(format!("http://{addr}/mcp")),
        args: vec![],
        env: vec![],
        timeout_secs: None,
        enabled: true,
    };

    let provider = McpProvider::connect(&cfg, |_| None, Duration::from_secs(10))
        .await
        .expect("http connect should succeed against a reachable endpoint");

    assert_eq!(
        provider.health().await,
        ProviderHealth::Ready,
        "an http server that lists tools must be Ready, not silently toolless"
    );

    let tools = provider.tools(&SessionContext::default()).await;
    let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
    assert!(
        names.contains(&"mcp__remote__ping"),
        "http server's tool must be namespaced and present, got {names:?}"
    );
}
