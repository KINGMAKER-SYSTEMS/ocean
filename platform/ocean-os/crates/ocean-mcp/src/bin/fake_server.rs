//! A minimal stdio MCP server used by the integration test. It implements just
//! enough of the protocol to exercise the client end-to-end: `initialize`,
//! `notifications/initialized` (ignored), `tools/list` (two tools, one page),
//! and `tools/call` (echoes args for `echo`, returns isError for `boom`).
//!
//! It also exercises the cache-invalidation and media paths:
//! - `shot` returns an `image` content block (OCEAN-48).
//! - `grow` emits a `notifications/tools/list_changed` notification and flips an
//!   internal flag so the *next* `tools/list` advertises an extra `grown` tool
//!   (OCEAN-32).
//! - `grow_flaky` does the same as `grow` (announce + grow), but additionally
//!   arms the next two `tools/list` calls to fail with a JSON-RPC error before
//!   succeeding — exercising the watcher's bounded re-fetch retry (OCEAN-175).
//!
//! And what a client must get right about answers:
//! - `ask` and `ping_back` put a request of the server's own to the client, under
//!   the id of the call, and answer the call with what the client replied.
//! - `hang` never answers; `cancelled` lists the requests the client gave up.
//! - `exit` ends the program in the middle of the call.
//! - `environment` lists the names of the variables the program was given.
//! - `structured` returns `structuredContent` only, `clip` a sound file.
//!
//! The first argument, if any, is the protocol version to answer with. If the
//! variable `FAKE_SERVER_LOG` names a file, each tool call adds a line to it.
//!
//! Built as a test binary; the integration test resolves its path via
//! `env!("CARGO_BIN_EXE_fake_server")` and spawns it as the MCP child.

use std::io::{BufRead, Write};

fn main() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();

    // Set true after the `grow`/`grow_flaky` tool is called; makes tools/list
    // advertise the extra `grown` tool so the test can observe the refreshed
    // snapshot.
    let mut grown = false;

    // Number of upcoming `tools/list` calls that should fail with a JSON-RPC
    // error before succeeding. Armed by `grow_flaky` to exercise the watcher's
    // bounded re-fetch retry (OCEAN-175): the snapshot must still end up fresh.
    let mut list_failures_remaining: u32 = 0;

    let version = std::env::args().nth(1);
    let version = version.as_deref().unwrap_or("2025-06-18");

    let mut log = std::env::var_os("FAKE_SERVER_LOG")
        .map(|path| {
            std::fs::File::options()
                .append(true)
                .create(true)
                .open(path)
        })
        .transpose()
        .unwrap();

    // The call that waits for the client's reply to a request of ours.
    let mut asking = None;
    let mut cancelled = Vec::new();

    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let msg: serde_json::Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => continue,
        };

        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let id = msg.get("id").cloned();

        // Notifications carry no id and expect no reply.
        let Some(id) = id else {
            if method == "notifications/cancelled" {
                cancelled.push(msg["params"]["requestId"].clone());
            }
            continue;
        };

        let tool = msg["params"]["name"].as_str().unwrap_or("");
        if let Some(log) = log.as_mut().filter(|_| !tool.is_empty()) {
            writeln!(log, "{tool}").unwrap();
        }
        if tool == "exit" {
            return;
        }
        let ask = match tool {
            "ask" => Some("elicitation/create"),
            "ping_back" => Some("ping"),
            _ => None,
        };
        if let Some(ask) = ask {
            asking = Some(id.clone());
            let request = serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": ask });
            writeln!(stdout, "{request}").ok();
            stdout.flush().ok();
            continue;
        }
        if tool == "hang" {
            continue;
        }

        let result = match method {
            // The client's reply to our own request.
            "" => {
                if asking.take().is_none_or(|call| call != id) {
                    continue;
                }
                let reply = msg.get("result").or(msg.get("error")).unwrap().to_string();
                serde_json::json!({ "content": [ { "type": "text", "text": reply } ] })
            }
            "initialize" => serde_json::json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": true } },
                "serverInfo": { "name": "fake-server", "version": "0.0.1" }
            }),
            "tools/list" if list_failures_remaining > 0 => {
                // Simulate a server that briefly errors on re-list right after a
                // tools/list_changed (OCEAN-175). The client/watcher must retry.
                list_failures_remaining -= 1;
                let resp = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32000, "message": "tools/list temporarily unavailable" }
                });
                writeln!(stdout, "{resp}").ok();
                stdout.flush().ok();
                continue;
            }
            "tools/list" => {
                let mut tools = vec![
                    serde_json::json!({
                        "name": "echo",
                        "description": "Echo the message argument back",
                        "inputSchema": {
                            "type": "object",
                            "properties": { "message": { "type": "string" } },
                            "required": ["message"]
                        }
                    }),
                    serde_json::json!({
                        "name": "boom",
                        "description": "Always returns a tool error",
                        "inputSchema": { "type": "object" }
                    }),
                    serde_json::json!({
                        "name": "shot",
                        "description": "Returns an image content block",
                        "inputSchema": { "type": "object" }
                    }),
                    serde_json::json!({
                        "name": "grow",
                        "description": "Announces tools/list_changed and grows the list",
                        "inputSchema": { "type": "object" }
                    }),
                    serde_json::json!({
                        "name": "grow_flaky",
                        "description": "Like grow, but fails the next two re-lists first",
                        "inputSchema": { "type": "object" }
                    }),
                ];
                for name in [
                    "ask",
                    "ping_back",
                    "hang",
                    "cancelled",
                    "structured",
                    "clip",
                    "exit",
                    "environment",
                ] {
                    tools.push(serde_json::json!({
                        "name": name,
                        "inputSchema": { "type": "object" }
                    }));
                }
                if grown {
                    tools.push(serde_json::json!({
                        "name": "grown",
                        "description": "Appeared after tools/list_changed",
                        "inputSchema": { "type": "object" }
                    }));
                }
                serde_json::json!({ "tools": tools })
            }
            "tools/call" => {
                let params = msg.get("params").cloned().unwrap_or_default();
                let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_default();
                match name {
                    "echo" => {
                        let m = args
                            .get("message")
                            .and_then(|m| m.as_str())
                            .unwrap_or("")
                            .to_string();
                        serde_json::json!({
                            "content": [ { "type": "text", "text": format!("echo: {m}") } ],
                            "isError": false
                        })
                    }
                    "boom" => serde_json::json!({
                        "content": [ { "type": "text", "text": "kaboom" } ],
                        "isError": true
                    }),
                    "shot" => serde_json::json!({
                        "content": [
                            { "type": "text", "text": "here is a screenshot" },
                            { "type": "image", "data": "aGVsbG8=", "mimeType": "image/png" }
                        ],
                        "isError": false
                    }),
                    "grow" => {
                        // Flip the flag, then emit the list_changed notification
                        // BEFORE the call result so the client's request loop
                        // observes it while draining toward the response.
                        grown = true;
                        let note = serde_json::json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/tools/list_changed"
                        });
                        writeln!(stdout, "{note}").ok();
                        stdout.flush().ok();
                        serde_json::json!({
                            "content": [ { "type": "text", "text": "grew the tool list" } ],
                            "isError": false
                        })
                    }
                    "grow_flaky" => {
                        // Same as `grow`, but arm the next two re-lists to fail so
                        // the watcher must retry before it can swap in the new
                        // snapshot (OCEAN-175). The cache must still end up fresh.
                        grown = true;
                        list_failures_remaining = 2;
                        let note = serde_json::json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/tools/list_changed"
                        });
                        writeln!(stdout, "{note}").ok();
                        stdout.flush().ok();
                        serde_json::json!({
                            "content": [ { "type": "text", "text": "grew the tool list (flaky re-list)" } ],
                            "isError": false
                        })
                    }
                    "cancelled" => serde_json::json!({
                        "content": [],
                        "structuredContent": { "requests": cancelled }
                    }),
                    "environment" => {
                        let names: Vec<_> = std::env::vars_os()
                            .map(|(name, _)| name.to_string_lossy().into_owned())
                            .collect();
                        serde_json::json!({
                            "content": [],
                            "structuredContent": { "names": names }
                        })
                    }
                    "structured" => serde_json::json!({
                        "content": [],
                        "structuredContent": { "answer": 42 }
                    }),
                    "clip" => serde_json::json!({
                        "content": [
                            { "type": "audio", "data": "AP8=", "mimeType": "audio/wav" }
                        ]
                    }),
                    other => serde_json::json!({
                        "content": [ { "type": "text", "text": format!("unknown tool: {other}") } ],
                        "isError": true
                    }),
                }
            }
            _ => {
                // Unknown method → JSON-RPC error.
                let resp = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": format!("method not found: {method}") }
                });
                writeln!(stdout, "{resp}").ok();
                stdout.flush().ok();
                continue;
            }
        };

        let resp = serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result });
        writeln!(stdout, "{resp}").ok();
        stdout.flush().ok();
    }
}
