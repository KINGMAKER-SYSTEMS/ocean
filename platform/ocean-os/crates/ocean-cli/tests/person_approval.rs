//! What `ocean-rs prompt` answers without a terminal, against a stub daemon.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    thread,
};

use serde_json::{json, Value};

const PERMISSION_ID: &str = "00000000-0000-0000-0000-000000000007";

/// Accept one request and return its connection, request line and body.
fn accept(listener: &TcpListener) -> (TcpStream, String, Value) {
    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    reader.read_line(&mut request).unwrap();
    let mut length = 0;
    loop {
        let mut header = String::new();
        assert_ne!(reader.read_line(&mut header).unwrap(), 0);
        let header = header.trim_end().to_ascii_lowercase();
        if header.is_empty() {
            break;
        }
        if let Some(value) = header.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let body = serde_json::from_slice(&body).unwrap_or_default();
    (reader.into_inner(), request.trim_end().to_owned(), body)
}

fn reply(mut stream: TcpStream, body: Value) {
    let body = body.to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

/// Ask one question during a turn. Returns the posted decision and stderr.
fn answer(flags: &[&str], person_required: bool) -> (Value, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let daemon = thread::spawn(move || {
        let (mut events, request, _) = accept(&listener);
        assert_eq!(request, "GET /v1/events HTTP/1.1");
        write!(
            events,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n"
        )
        .unwrap();
        let (turn, request, prompt) = accept(&listener);
        assert_eq!(request, "POST /v1/prompt HTTP/1.1");
        let question = json!({
            "id": PERMISSION_ID,
            "at": "2026-12-23T00:00:00Z",
            "request_id": prompt["request_id"],
            "permission_id": PERMISSION_ID,
            "type": "permission_request",
            "tool": "land_pr",
            "reason": "permission required for land_pr",
            "args": {"number": 7},
            "person_required": person_required,
        });
        write!(events, "data: {question}\n\n").unwrap();
        let (decided, request, decision) = accept(&listener);
        assert_eq!(
            request,
            format!("POST /v1/permissions/{PERMISSION_ID}/decision HTTP/1.1")
        );
        assert_eq!(decision["decision_token"], prompt["decision_token"]);
        reply(
            decided,
            json!({"ok": true, "permission_id": PERMISSION_ID, "message": "recorded"}),
        );
        reply(
            turn,
            json!({"ok": true, "wall_ms": 0, "stdout": "", "stderr": ""}),
        );
        decision
    });
    let output = Command::new(env!("CARGO_BIN_EXE_ocean-rs"))
        .env_remove("OCEAN_CLI_PERMISSION")
        .env("NO_PROXY", "*")
        .args(["--url", &url, "prompt"])
        .args(flags)
        .arg("land it")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let decision = daemon.join().unwrap();
    assert!(output.status.success());
    (
        decision,
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn no_flag_allows_a_call_that_needs_a_person() {
    for flags in [
        &["--permission-mode", "allow"][..],
        &["--yolo"],
        &["--yolo", "--permission-mode", "allow"],
    ] {
        let (decision, stderr) = answer(flags, true);
        assert_eq!(decision["decision"], "deny", "{decision}");
        assert!(decision.get("by_person").is_none(), "{decision}");
        assert!(
            stderr.contains("tool 'land_pr' denied: only a person"),
            "{stderr}"
        );
    }

    let (decision, _) = answer(&["--permission-mode", "allow"], false);
    assert_eq!(decision["decision"], "allow_session");
}
