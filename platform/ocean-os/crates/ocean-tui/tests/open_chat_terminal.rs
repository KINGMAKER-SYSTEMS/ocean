//! A saved chat that is opened in the real program, in a terminal, against a stub
//! daemon.
#![cfg(unix)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

mod terminal;
use terminal::Terminal;

const CHAT: &str = "00000000-0000-0000-0000-000000000009";

#[derive(Default)]
struct Daemon {
    /// It answers nothing about the chat.
    silent: bool,
    /// What it was asked about the chat.
    asked: Vec<String>,
}

fn window(start: usize, transcript: Value, calls: Value) -> Value {
    json!({
        "id": CHAT, "created_ms": 1, "updated_ms": 1, "model": "fake-ok", "provider": "fake",
        "turns": 9, "title": "", "state": "errored", "last_turn_error": "overloaded",
        "resumable": true, "transcript_start": format!("{start}-1"), "has_older": start > 0,
        "transcript": transcript, "tool_context": calls,
    })
}

impl terminal::Daemon for Daemon {
    fn answer(&mut self, route: &str, _body: Value) -> Option<Value> {
        let sync = format!("GET /v1/sessions/{CHAT}/sync?limit=200&running=true");
        let page = format!("GET /v1/sessions/{CHAT}?limit=200&before=3-1");
        if route.starts_with(&format!("GET /v1/sessions/{CHAT}")) {
            self.asked.push(route.to_owned());
            if self.silent {
                return None;
            }
        }
        match route {
            "GET /health" => {
                Some(json!({"ok": true, "service": "ocean", "version": "1", "backend": "native"}))
            }
            route if route == sync => Some(json!({
                "ok": true, "session_id": CHAT,
                "fence": {"event_id": CHAT},
                "snapshot": {
                    "session_id": CHAT, "model": "fake-ok", "provider": "fake",
                    "transcript": [{"role": "assistant", "text": "only words"}],
                },
                "window": window(
                    3,
                    json!([
                        {"role": "notice", "text": "anthropic login main: usage limit reached"},
                        {"role": "assistant", "text": ""},
                        {"role": "tool", "tool_name": "edit", "text": "ok", "call": 0},
                        {"role": "tool", "tool_name": "bash", "text": "1 test failed",
                            "is_error": true, "call": 1},
                        {"role": "assistant", "text": "One test still fails."},
                    ]),
                    json!([
                        {"kind": "call", "tool_call_id": "1", "tool_name": "edit", "arguments":
                            {"path": "a.rs", "old_string": "one", "new_string": "two changed"}},
                        {"kind": "call", "tool_call_id": "2", "tool_name": "bash", "arguments":
                            {"command": "cargo test"}},
                    ]),
                ),
            })),
            route if route == page => Some(json!({
                "ok": true,
                "session": window(0, json!([{"role": "user", "text": "the first prompt"}]), json!([])),
            })),
            _ => None,
        }
    }
}

fn open(daemon: &Arc<Mutex<Daemon>>) -> Terminal {
    Terminal::open(daemon, (30, 100), |config| {
        let folder = config.join("sessions").join("fixture");
        std::fs::create_dir_all(&folder).unwrap();
        // `--session` finds the chat by this file, and shows it without a daemon.
        let file = json!({
            "id": CHAT, "cwd": config, "updated_ms": 1, "messages": [
                {"role": "user", "content": "the text of the file"},
            ],
        });
        std::fs::write(folder.join(format!("{CHAT}.json")), file.to_string()).unwrap();
        vec!["--session".into(), CHAT.into()]
    })
}

#[test]
fn a_saved_chat_opens_with_its_calls_and_reads_back() {
    let daemon = Arc::new(Mutex::new(Daemon::default()));
    let mut terminal = open(&daemon);
    let screen = terminal.until("turn failed");
    for part in [
        "3 earlier messages, PageUp loads them",
        "anthropic login main: usage limit reached",
        "tools · 2 · 1 failed · 1 done",
        "One test still fails.",
    ] {
        assert!(screen.contains(part), "{part}:\n{screen}");
    }
    terminal.press("\x0f");
    let screen = terminal.until("two changed");
    assert!(screen.contains("1 test failed"), "{screen}");

    terminal.send("\x1b[5~");
    let screen = terminal.until("the first prompt");
    assert!(!screen.contains("earlier messages"), "{screen}");
    let asked = &daemon.lock().unwrap().asked;
    assert!(
        asked.iter().any(|route| route.ends_with("before=3-1")),
        "{asked:?}"
    );
}

#[test]
fn a_chat_opens_from_its_file_while_no_daemon_answers_for_it() {
    let daemon = Arc::new(Mutex::new(Daemon {
        silent: true,
        ..Daemon::default()
    }));
    open(&daemon).until("the text of the file");
    assert!(!daemon.lock().unwrap().asked.is_empty());
}
