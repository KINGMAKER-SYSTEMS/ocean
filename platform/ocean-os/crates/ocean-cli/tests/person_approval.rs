//! What `ocean-rs prompt` answers with and without a terminal, against a stub
//! daemon.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use serde_json::{json, Value};

const FIRST: &str = "00000000-0000-0000-0000-000000000007";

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

/// A stub daemon with one turn that waits for its first question.
struct Turn {
    listener: TcpListener,
    events: TcpStream,
    response: TcpStream,
    prompt: Value,
}

impl Turn {
    fn accept(listener: TcpListener) -> Self {
        let (mut events, request, _) = accept(&listener);
        assert_eq!(request, "GET /v1/events HTTP/1.1");
        write!(
            events,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n"
        )
        .unwrap();
        let (response, request, prompt) = accept(&listener);
        assert_eq!(request, "POST /v1/prompt HTTP/1.1");
        Self {
            listener,
            events,
            response,
            prompt,
        }
    }

    fn tell(&mut self, permission_id: &str, mut event: Value) {
        event["id"] = permission_id.into();
        event["at"] = "2026-12-23T00:00:00Z".into();
        event["request_id"] = self.prompt["request_id"].clone();
        event["permission_id"] = permission_id.into();
        write!(self.events, "data: {event}\n\n").unwrap();
    }

    fn ask(&mut self, permission_id: &str, tool: &str, person_required: bool) {
        self.tell(
            permission_id,
            json!({
                "type": "permission_request",
                "tool": tool,
                "reason": format!("permission required for {tool}"),
                "args": {"number": 7},
                "person_required": person_required,
            }),
        );
    }

    /// Take one decision, then end the turn.
    fn finish(self) -> Value {
        let (decided, request, decision) = accept(&self.listener);
        let permission_id = &decision["permission_id"];
        assert_eq!(
            request,
            format!(
                "POST /v1/permissions/{}/decision HTTP/1.1",
                permission_id.as_str().unwrap()
            )
        );
        assert_eq!(decision["decision_token"], self.prompt["decision_token"]);
        reply(
            decided,
            json!({"ok": true, "permission_id": permission_id, "message": "recorded"}),
        );
        reply(
            self.response,
            json!({"ok": true, "wall_ms": 0, "stdout": "", "stderr": ""}),
        );
        decision
    }
}

fn prompt_command(listener: &TcpListener) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-rs"));
    command
        .env_remove("OCEAN_CLI_PERMISSION")
        .env("NO_PROXY", "*")
        .arg("--url")
        .arg(format!("http://{}", listener.local_addr().unwrap()))
        .args(["prompt", "land it"]);
    command
}

/// Ask one question during a turn without a terminal. Returns the posted
/// decision and stderr.
fn answer(flags: &[&str], person_required: bool) -> (Value, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut command = prompt_command(&listener);
    let daemon = thread::spawn(move || {
        let mut turn = Turn::accept(listener);
        turn.ask(FIRST, "land_pr", person_required);
        turn.finish()
    });
    let output = command.args(flags).stdin(Stdio::null()).output().unwrap();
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

    for flags in [&["--permission-mode", "allow"][..], &["--yolo"]] {
        let (decision, _) = answer(flags, false);
        assert_eq!(decision["decision"], "allow_session", "{flags:?}");
    }
}

/// Our side of a terminal: what the command wrote to it, and our keys.
#[cfg(unix)]
struct Terminal {
    keys: std::fs::File,
    output: std::sync::mpsc::Receiver<String>,
    shown: String,
}

#[cfg(unix)]
impl Terminal {
    /// A new terminal, and the end that belongs to the command.
    fn open() -> (Self, std::os::fd::OwnedFd) {
        use std::os::fd::{FromRawFd, OwnedFd};

        let (mut ours, mut theirs) = (0, 0);
        // SAFETY: openpty fills in two descriptors that nothing else owns, and
        // takes null for the settings we leave alone.
        let (ours, theirs) = unsafe {
            let opened = libc::openpty(
                &mut ours,
                &mut theirs,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            assert_eq!(opened, 0);
            (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs))
        };
        let keys = std::fs::File::from(ours);
        let mut screen = keys.try_clone().unwrap();
        let (tx, output) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(length @ 1..) = screen.read(&mut bytes) {
                let text = String::from_utf8_lossy(&bytes[..length]).into_owned();
                if tx.send(text).is_err() {
                    break;
                }
            }
        });
        let terminal = Self {
            keys,
            output,
            shown: String::new(),
        };
        (terminal, theirs)
    }

    /// Everything shown up to and including `text`.
    fn wait_for(&mut self, text: &str) -> String {
        loop {
            if let Some(at) = self.shown.find(text) {
                return self.shown.drain(..at + text.len()).collect();
            }
            match self.output.recv_timeout(Duration::from_secs(20)) {
                Ok(more) => self.shown.push_str(&more),
                Err(_) => panic!("{text:?} never came after {:?}", self.shown),
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn a_question_that_ocean_closed_makes_way_for_the_next_one() {
    const SECOND: &str = "00000000-0000-0000-0000-000000000008";
    const CHOICES: &str = "[d]eny (default: deny) > ";

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (mut terminal, theirs) = Terminal::open();
    let mut command = prompt_command(&listener)
        .stdin(theirs.try_clone().unwrap())
        .stderr(theirs)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut turn = Turn::accept(listener);

    turn.ask(FIRST, "land_pr", true);
    assert!(terminal.wait_for(CHOICES).contains("'land_pr' wants"));
    // Somebody starts to answer, but the ten minutes are over.
    terminal.keys.write_all(b"a").unwrap();
    terminal.wait_for("a");
    turn.tell(
        FIRST,
        json!({
            "type": "permission_decision",
            "allowed": false,
            "reason": "nobody answered in ten minutes",
        }),
    );
    terminal.wait_for("'land_pr' no longer waits for an answer: nobody answered in ten minutes");
    turn.ask(SECOND, "stop_run", true);
    assert!(terminal.wait_for(CHOICES).contains("'stop_run' wants"));

    // The key pressed before is gone: with it, this line would be a deny. A line
    // typed in the moment before the question starts to read is dropped too, so
    // type until it counts.
    let decision = thread::spawn(move || turn.finish());
    for _ in 0..40 {
        if decision.is_finished() {
            break;
        }
        terminal.keys.write_all(b"a\n").unwrap();
        thread::sleep(Duration::from_millis(500));
    }
    if !decision.is_finished() {
        command.kill().unwrap();
        panic!("no answer was posted");
    }
    let decision = decision.join().unwrap();
    assert_eq!(decision["permission_id"], SECOND, "{decision}");
    assert_eq!(decision["decision"], "allow", "{decision}");
    assert_eq!(decision["by_person"], true, "{decision}");
    assert!(command.wait().unwrap().success());
}
