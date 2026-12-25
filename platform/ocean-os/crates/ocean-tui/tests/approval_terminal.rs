//! Questions of a running turn in the real program, in a terminal, against a stub
//! daemon.
#![cfg(unix)]

use std::{
    sync::{atomic::Ordering, Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::{json, Value};

mod terminal;
use terminal::Terminal;

const CHAT: &str = "00000000-0000-0000-0000-000000000009";
const TURN: &str = "00000000-0000-0000-0000-00000000000a";

#[derive(Default)]
struct Daemon {
    /// The secret of the turn.
    token: Value,
    question: Option<Value>,
    decisions: Vec<Value>,
}

impl Daemon {
    fn ask(&mut self, number: u8, command: &str) {
        self.question = Some(json!({
            "permission_id": format!("00000000-0000-0000-0000-0000000000b{number}"),
            "request_id": TURN, "session_id": CHAT, "tool": "bash",
            "reason": "permission required for bash", "args": { "command": command },
            "created_at": "2026-01-01T00:00:00Z", "can_always_allow": true,
        }));
    }
}

impl terminal::Daemon for Daemon {
    fn answer(&mut self, route: &str, body: Value) -> Option<Value> {
        if route.starts_with("POST /v1/permissions/") {
            self.question = None;
            self.decisions.push(body);
            return Some(json!({
                "ok": true, "permission_id": TURN, "message": "recorded",
            }));
        }
        let sync = format!("GET /v1/sessions/{CHAT}/sync?limit=200&running=true");
        match route {
            "GET /health" => {
                Some(json!({"ok": true, "service": "ocean", "version": "1", "backend": "native"}))
            }
            route if route == sync => Some(json!({
                "ok": true, "session_id": CHAT, "fence": {"event_id": CHAT},
                "snapshot": {
                    "session_id": CHAT, "model": "fake-ok", "provider": "fake",
                    "transcript": [{"role": "assistant", "text": "ready when you are"}],
                },
            })),
            "POST /v1/agent/turns" => {
                self.token = body["decision_token"].clone();
                Some(json!({
                    "ok": true, "turn_id": TURN, "session_id": CHAT, "status": "running",
                    "event_id_prefix": "",
                }))
            }
            // It ends at once. After each new start the program asks what waits.
            "GET /v1/events" => Some(json!({})),
            "GET /v1/permissions" => Some(json!({
                "ok": true, "permissions": self.question.iter().collect::<Vec<_>>(),
            })),
            "GET /v1/running" => Some(json!({
                "ok": true, "needs_you": [], "running": [{
                    "turn": TURN, "chat": CHAT, "title": "Fix the build", "kind": "chat",
                    "model": null, "folder": null, "state": "running", "started_ms": 1,
                    "tool": null,
                }],
            })),
            _ => None,
        }
    }
}

fn wait_for(what: &str, terminal: &Terminal, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        let screen = terminal.screen.lock().unwrap().screen().contents();
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "{what}:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_question_rings_once_is_read_whole_and_gets_each_answer() {
    let daemon = Arc::new(Mutex::new(Daemon::default()));
    let mut terminal = Terminal::open(&daemon, (30, 100), |config| {
        let folder = config.join("sessions").join("fixture");
        std::fs::create_dir_all(&folder).unwrap();
        let file = json!({ "id": CHAT, "cwd": config, "updated_ms": 1, "messages": [] });
        std::fs::write(folder.join(format!("{CHAT}.json")), file.to_string()).unwrap();
        vec!["--session".into(), CHAT.into()]
    });
    terminal.until("ready when you are");
    terminal.press("go\r");
    wait_for("the turn", &terminal, || {
        daemon.lock().unwrap().token.is_string()
    });

    let decided = |terminal: &Terminal, count: usize| {
        wait_for("a decision", terminal, || {
            daemon.lock().unwrap().decisions.len() >= count
        });
        daemon.lock().unwrap().decisions[count - 1].clone()
    };
    let bells = terminal.bells.clone();
    let rung = || bells.load(Ordering::Relaxed);

    // Nobody looks, and the command is longer than the window.
    terminal.send("\x1b[O");
    std::thread::sleep(Duration::from_millis(300));
    let command: Vec<_> = (0..60).map(|line| format!("echo {line}.")).collect();
    daemon.lock().unwrap().ask(1, &command.join("\n"));
    let screen = terminal.until("more lines above");
    assert!(screen.contains("echo 59."), "{screen}");
    wait_for("the bell", &terminal, || rung() == 1);
    terminal.send("\x1b[I");
    let mut presses = 0;
    while daemon.lock().unwrap().decisions.is_empty() {
        terminal.press("\x19");
        presses += 1;
        assert!(presses < 20, "{}", terminal.until(""));
        std::thread::sleep(Duration::from_millis(300));
    }
    assert!(presses > 2, "it was allowed after {presses} presses");
    let decision = decided(&terminal, 1);
    assert_eq!(decision["decision"], "allow");
    assert_eq!(decision["by_person"], true);
    assert_eq!(decision["decision_token"], daemon.lock().unwrap().token);

    daemon.lock().unwrap().ask(2, "make short");
    let screen = terminal.until("command: make short");
    assert!(screen.contains("Allow every bash call until this run ends"));
    assert!(screen.contains("▎ Run in "), "{screen}");
    terminal.press("\x12");
    assert_eq!(decided(&terminal, 2)["decision"], "allow_session");

    daemon.lock().unwrap().ask(3, "rm -rf target");
    terminal.until("command: rm -rf target");
    terminal.press("\x0e");
    terminal.until("tell the agent why");
    terminal.press("use make clean\r");
    let decision = decided(&terminal, 3);
    assert_eq!(decision["decision"], "deny");
    assert_eq!(decision["reason"], "use make clean");
    assert_eq!(rung(), 1, "it rang while somebody looked");
}
