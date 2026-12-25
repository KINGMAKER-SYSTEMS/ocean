//! A tiny stdio LSP server for tests (mirrors ocean-mcp's fake_server pattern).
//!
//! Speaks just enough of the protocol to exercise the client + tool end to end:
//! - `initialize` / `initialized`
//! - `textDocument/didOpen` → immediately publishes one diagnostic for each line
//!   that contains the string `BUG`
//! - `textDocument/didSave` → a little later publishes one for each line with the
//!   string `LATE` as well, as a compiler does that runs then
//! - `textDocument/definition` → a fixed location (line 1 of the same file)
//! - `textDocument/hover` → markdown contents naming the requested position
//! - `textDocument/references` → two fixed locations
//! - `textDocument/rename` → a WorkspaceEdit replacing chars 3..6 of line 0
//! - `workspace/symbol` → one symbol, named after the query and the third argument.
//!   In the mode `loading` there is none during the first second
//! - `shutdown` / `exit`
//!
//! Deliberately synchronous, std-only: no tokio, no deps beyond serde_json.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn main() {
    // Optional lifecycle fixture controls; normal protocol tests need no args. The
    // receipt is a file that gets the process id and some of the messages.
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("");
    let receipt = args.get(2).map(std::path::Path::new);
    let note = |line: String| {
        if let Some(path) = receipt {
            let mut log = std::fs::OpenOptions::new();
            let mut log = log.create(true).append(true).open(path).unwrap();
            writeln!(log, "{line}").unwrap();
        }
    };
    note(std::process::id().to_string());
    let label = args.get(3).map(String::as_str).unwrap_or("fake");
    let mut texts: HashMap<String, String> = HashMap::new();
    let mut loaded_at = Instant::now();
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut out = std::io::stdout();

    while let Some(msg) = read_frame(&mut reader) {
        let Ok(v) = serde_json::from_str::<Value>(&msg) else {
            continue;
        };
        let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let id = v.get("id").cloned();
        match method {
            "initialize" => {
                if mode == "hang" {
                    loop {
                        std::thread::sleep(Duration::from_secs(60));
                    }
                }
                if mode == "reject" {
                    respond_err(&mut out, id.unwrap(), -32603, "initialize rejected");
                    continue;
                }
                respond(
                    &mut out,
                    id,
                    json!({ "capabilities": { "textDocumentSync": 1, "hoverProvider": true,
                        "definitionProvider": true, "referencesProvider": true,
                        "renameProvider": true } }),
                );
            }
            "initialized" => {
                if mode == "loading" {
                    let loading = Duration::from_secs(1);
                    loaded_at = Instant::now() + loading;
                    let progress = |kind| json!({ "token": 1, "value": { "kind": kind } });
                    notify(&mut out, "$/progress", progress("begin"));
                    std::thread::spawn(move || {
                        std::thread::sleep(loading);
                        notify(&mut std::io::stdout(), "$/progress", progress("end"));
                    });
                }
            }
            "textDocument/didOpen" | "textDocument/didChange" => {
                let (uri, text) = if method == "textDocument/didOpen" {
                    (
                        v["params"]["textDocument"]["uri"].as_str().unwrap_or(""),
                        v["params"]["textDocument"]["text"].as_str().unwrap_or(""),
                    )
                } else {
                    (
                        v["params"]["textDocument"]["uri"].as_str().unwrap_or(""),
                        v["params"]["contentChanges"][0]["text"]
                            .as_str()
                            .unwrap_or(""),
                    )
                };
                // Exercise delayed and absent publishes after a document sync.
                texts.insert(uri.to_owned(), text.to_owned());
                if text.contains("NO_PUBLISH") {
                    continue;
                }
                if method == "textDocument/didChange" {
                    std::thread::sleep(Duration::from_millis(50));
                }
                publish(&mut out, uri, text, &["BUG"]);
            }
            "textDocument/didSave" => {
                let uri = v["params"]["textDocument"]["uri"].as_str().unwrap_or("");
                note(format!("didSave {}", uri.rsplit('/').next().unwrap()));
                let text = texts.get(uri).cloned().unwrap_or_default();
                let uri = uri.to_owned();
                if text.contains("LATE") {
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(300));
                        publish(&mut std::io::stdout(), &uri, &text, &["BUG", "LATE"]);
                    });
                }
            }
            "workspace/symbol" => {
                let name = format!("{}_{label}", v["params"]["query"].as_str().unwrap_or(""));
                let symbol = json!({ "name": name, "kind": 12 });
                let is_loaded = Instant::now() >= loaded_at;
                let found: Vec<Value> = is_loaded.then_some(symbol).into_iter().collect();
                respond(&mut out, id, json!(found));
            }
            "textDocument/definition" => {
                let uri = v["params"]["textDocument"]["uri"].as_str().unwrap_or("");
                respond(
                    &mut out,
                    id,
                    json!({ "uri": uri, "range": { "start": { "line": 0, "character": 0 },
                                                    "end": { "line": 0, "character": 1 } } }),
                );
            }
            "textDocument/references" => {
                let uri = v["params"]["textDocument"]["uri"].as_str().unwrap_or("");
                respond(
                    &mut out,
                    id,
                    json!([
                        { "uri": uri, "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } } },
                        { "uri": uri, "range": { "start": { "line": 2, "character": 0 }, "end": { "line": 2, "character": 1 } } }
                    ]),
                );
            }
            "textDocument/hover" => {
                let line = v["params"]["position"]["line"].as_u64().unwrap_or(0);
                let chr = v["params"]["position"]["character"].as_u64().unwrap_or(0);
                respond(
                    &mut out,
                    id,
                    json!({ "contents": { "kind": "markdown",
                        "value": format!("hover at {line}:{chr}") } }),
                );
            }
            "textDocument/rename" => {
                let uri = v["params"]["textDocument"]["uri"].as_str().unwrap_or("");
                let new_name = v["params"]["newName"].as_str().unwrap_or("renamed");
                respond(
                    &mut out,
                    id,
                    json!({ "changes": { uri: [
                        { "range": { "start": { "line": 0, "character": 3 },
                                      "end": { "line": 0, "character": 6 } },
                          "newText": new_name }
                    ]}}),
                );
            }
            "fixture/terminal" => {
                #[cfg(unix)]
                {
                    if mode == "eof" {
                        use std::os::fd::FromRawFd;
                        // Fixture only: close stdout while deliberately remaining alive.
                        drop(unsafe { std::os::fd::OwnedFd::from_raw_fd(1) });
                    } else {
                        out.write_all(b"Content-Length: invalid\r\n\r\n").unwrap();
                        out.flush().unwrap();
                    }
                    loop {
                        std::thread::sleep(Duration::from_secs(60));
                    }
                }
            }
            "shutdown" => {
                note("shutdown".into());
                if mode == "stubborn" {
                    loop {
                        std::thread::sleep(Duration::from_secs(60));
                    }
                }
                respond(&mut out, id, Value::Null);
            }
            "exit" => {
                note("exit".into());
                return;
            }
            _ => {
                if let Some(id) = id {
                    respond_err(&mut out, id, -32601, "method not found");
                }
            }
        }
    }
}

fn read_frame<R: BufRead>(reader: &mut R) -> Option<String> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some(v) = line.strip_prefix("Content-Length:") {
            content_length = v.trim().parse().ok();
        }
    }
    let len = content_length?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

/// Report an error for every line of `text` that has one of `words`.
fn publish<W: Write>(out: &mut W, uri: &str, text: &str, words: &[&str]) {
    let lines = text.lines().enumerate();
    let bad = lines.filter(|(_, line)| words.iter().any(|word| line.contains(word)));
    let errors = bad.map(|(at, line)| {
        json!({ "range": { "start": { "line": at, "character": 0 },
                           "end": { "line": at, "character": 3 } },
                "severity": 1, "message": format!("found the string {line}") })
    });
    let errors: Vec<Value> = errors.collect();
    let params = json!({ "uri": uri, "diagnostics": errors });
    notify(out, "textDocument/publishDiagnostics", params);
}

/// In one piece, because another thread may write as well.
fn write_frame<W: Write>(out: &mut W, body: &str) {
    let frame = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
    let _ = out.write_all(frame.as_bytes());
    let _ = out.flush();
}

fn respond<W: Write>(out: &mut W, id: Option<Value>, result: Value) {
    let body = json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "result": result });
    write_frame(out, &body.to_string());
}

fn respond_err<W: Write>(out: &mut W, id: Value, code: i64, message: &str) {
    let body = json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
    write_frame(out, &body.to_string());
}

fn notify<W: Write>(out: &mut W, method: &str, params: Value) {
    let body = json!({ "jsonrpc": "2.0", "method": method, "params": params });
    write_frame(out, &body.to_string());
}
