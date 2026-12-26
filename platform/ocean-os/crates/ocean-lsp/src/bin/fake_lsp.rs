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
//! - `workspace/willRenameFiles` → `use old;` becomes `use new;` in every file of the
//!   folder that it knows, as in the texts that it read at its start, unless a file is
//!   open. In the mode `plain` it says that it cannot do this
//! - `textDocument/codeAction` → for each `BUG` of a problem two repairs of the same
//!   name, one with its edit and one that has to be resolved, and one that is a
//!   command; for a whole file one that sorts its lines
//! - `textDocument/formatting` → no spaces at the ends of lines
//! - `shutdown` / `exit`
//!
//! In the mode `gated` it loads until the folder has a file `loaded`, and it answers a
//! rename and a question for repairs only when there is a file `answer`.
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
    let mut root = String::new();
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
                root = v["params"]["rootUri"].as_str().unwrap_or("").to_owned();
                read_folder(&root, &mut texts);
                let mut capabilities = json!({ "textDocumentSync": 1, "hoverProvider": true,
                    "definitionProvider": true, "referencesProvider": true,
                    "renameProvider": true });
                if mode != "plain" {
                    let renames = json!({ "filters": [{ "pattern": { "glob": "**/*.rs" } }] });
                    capabilities["workspace"] = json!({ "fileOperations": {
                        "willRename": renames, "didRename": renames } });
                    capabilities["codeActionProvider"] = json!({ "resolveProvider": true });
                    capabilities["documentFormattingProvider"] = json!(true);
                }
                respond(&mut out, id, json!({ "capabilities": capabilities }));
            }
            "initialized" => {
                if mode == "loading" || mode == "gated" {
                    let loading = Duration::from_secs(1);
                    loaded_at = Instant::now() + loading;
                    let gate = (mode == "gated").then(|| root.clone());
                    let progress = |kind| json!({ "token": 1, "value": { "kind": kind } });
                    notify(&mut out, "$/progress", progress("begin"));
                    std::thread::spawn(move || {
                        match gate {
                            Some(root) => wait_for(&root, "loaded"),
                            None => std::thread::sleep(loading),
                        }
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
                if mode == "gated" {
                    note("rename".into());
                    wait_for(&root, "answer");
                }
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
            "workspace/willRenameFiles" => {
                let stem = |which: &str| {
                    let uri = v["params"]["files"][0][which].as_str().unwrap_or("");
                    let name = uri.rsplit('/').next().unwrap_or("");
                    name.trim_end_matches(".rs").to_owned()
                };
                let (old, new) = (format!("use {};", stem("oldUri")), stem("newUri"));
                let edits = texts.iter().filter_map(|(uri, text)| {
                    let at = text.lines().position(|line| line == old)?;
                    let edit = edit(at, 4, at, old.len() - 1, &new);
                    Some((uri.clone(), json!([edit])))
                });
                let changes: serde_json::Map<String, Value> = edits.collect();
                let answer = (!changes.is_empty()).then(|| json!({ "changes": changes }));
                respond(&mut out, id, answer.unwrap_or(Value::Null));
            }
            "workspace/didRenameFiles" => {
                let file = &v["params"]["files"][0];
                let name = |which: &str| file[which].as_str().unwrap().replace(&root, "");
                note(format!("didRename {} {}", name("oldUri"), name("newUri")));
            }
            "textDocument/codeAction" => {
                if mode == "gated" {
                    note("codeAction".into());
                    wait_for(&root, "answer");
                }
                let uri = v["params"]["textDocument"]["uri"].as_str().unwrap_or("");
                let context = &v["params"]["context"];
                let mut actions = Vec::new();
                if context["only"][0] == "quickfix" {
                    for problem in context["diagnostics"].as_array().into_iter().flatten() {
                        // Only the server knows this field.
                        assert_eq!(problem["code"], 7);
                        let line = problem["range"]["start"]["line"].as_u64().unwrap() as usize;
                        let fix = |text: String| json!({ "changes": { uri: [edit(line, 0, line, 3, &text)] } });
                        let bugs = problem["message"].as_str().unwrap().matches("BUG");
                        for (n, _) in bugs.enumerate() {
                            let n = if n == 0 { String::new() } else { n.to_string() };
                            actions.extend([
                                json!({ "title": "Replace\nBUG", "edit": fix(format!("fixed{n}")) }),
                                json!({ "title": "Replace\nBUG", "data": fix(format!("FIXED{n}")) }),
                            ]);
                        }
                        actions.extend([
                            json!({ "title": "Run a script", "command": {
                                "title": "", "command": "fake.run", "arguments": [] } }),
                            json!({ "title": "Not now", "disabled": { "reason": "" } }),
                        ]);
                    }
                } else {
                    let text = texts.get(uri).cloned().unwrap_or_default();
                    let mut lines: Vec<&str> = text.lines().collect();
                    lines.sort_unstable();
                    let sorted = lines.join("\n") + "\n";
                    let whole = edit(0, 0, lines.len(), 0, &sorted);
                    actions.push(json!({ "title": "Sort the lines",
                        "kind": "source.organizeImports.fake",
                        "edit": { "changes": { uri: [whole] } } }));
                    let nobody_asked = edit(0, 0, lines.len(), 0, "");
                    actions.push(json!({ "title": "Remove everything", "kind": "quickfix",
                        "edit": { "changes": { uri: [nobody_asked] } } }));
                }
                respond(&mut out, id, json!(actions));
            }
            "codeAction/resolve" => {
                let mut action = v["params"].clone();
                if !action["data"].is_null() {
                    action["edit"] = action["data"].take();
                }
                respond(&mut out, id, action);
            }
            "workspace/executeCommand" => {
                note("executeCommand".into());
                respond(&mut out, id, Value::Null);
            }
            "textDocument/formatting" => {
                let uri = v["params"]["textDocument"]["uri"].as_str().unwrap_or("");
                let text = texts.get(uri).cloned().unwrap_or_default();
                let edits = text.lines().enumerate().filter_map(|(at, line)| {
                    let kept = line.trim_end().len();
                    (kept < line.len()).then(|| edit(at, kept, at, line.len(), ""))
                });
                respond(&mut out, id, json!(edits.collect::<Vec<_>>()));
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

/// Learn the files in the folder `root`, as a server does when it starts.
fn read_folder(root: &str, texts: &mut HashMap<String, String>) {
    let folder = root.strip_prefix("file://").unwrap_or(root);
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".rs") {
            if let Ok(text) = std::fs::read_to_string(entry.path()) {
                texts.insert(format!("{root}/{name}"), text);
            }
        }
    }
}

/// Wait until the folder `root` has a file with this name, but not for ever.
fn wait_for(root: &str, name: &str) {
    let file = std::path::Path::new(root.strip_prefix("file://").unwrap_or(root)).join(name);
    let started = Instant::now();
    while !file.exists() && started.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn edit(line: usize, from: usize, end: usize, to: usize, text: &str) -> Value {
    json!({ "range": { "start": { "line": line, "character": from },
                       "end": { "line": end, "character": to } },
            "newText": text })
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
                "severity": 1, "code": 7, "message": format!("found the string {line}") })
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
