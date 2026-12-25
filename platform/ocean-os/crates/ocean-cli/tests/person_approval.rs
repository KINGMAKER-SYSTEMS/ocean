//! What `ocean-rs prompt` answers with and without a terminal, against a stub
//! daemon.

mod stub;

#[cfg(unix)]
use std::{
    io::{Read, Write},
    time::Duration,
};
use std::{
    process::{Command, Stdio},
    thread,
};

use serde_json::{json, Value};
use stub::{accepted, done, message, Request, Stub};

const FIRST: &str = "00000000-0000-0000-0000-000000000007";

/// A stub daemon with one turn that waits for its first question.
struct Turn {
    daemon: Stub,
    request: Value,
    news: usize,
}

impl Turn {
    fn accept(daemon: Stub) -> Self {
        let turn = daemon.turn();
        let request = turn.body.clone();
        turn.reply(accepted(&request));
        Self {
            daemon,
            request,
            news: 0,
        }
    }

    fn tell(&mut self, held: Request, fields: Value) {
        assert!(held.line.starts_with("GET /v1/messages/"), "{}", held.line);
        self.news += 1;
        held.reply(message(&self.request, &self.news.to_string(), fields));
    }

    /// The turn waits for the answers to these questions now.
    fn ask(&mut self, questions: &[(&str, &str, bool)]) {
        let permissions: Vec<_> = questions
            .iter()
            .map(|(permission_id, tool, person_required)| {
                json!({
                    "permission_id": permission_id,
                    "request_id": self.request["message_id"],
                    "tool": tool,
                    "reason": format!("permission required for {tool}"),
                    "args": {"number": 7},
                    "created_at": "2026-12-23T00:00:00Z",
                    "person_required": person_required,
                })
            })
            .collect();
        let held = self.daemon.next();
        self.tell(held, json!({"permissions": permissions}));
    }

    /// Take one decision, then end the turn.
    fn finish(mut self) -> Value {
        // The command asks for news before or after it decides.
        let mut next = self.daemon.next();
        let mut held = None;
        if next.line.starts_with("GET ") {
            held = Some(std::mem::replace(&mut next, self.daemon.next()));
        }
        let decision = next.body.clone();
        let permission_id = &decision["permission_id"];
        assert_eq!(
            next.line,
            format!(
                "POST /v1/permissions/{}/decision",
                permission_id.as_str().unwrap()
            )
        );
        assert_eq!(decision["decision_token"], self.request["decision_token"]);
        next.reply(json!({"ok": true, "permission_id": permission_id, "message": "recorded"}));
        let held = held.unwrap_or_else(|| self.daemon.next());
        self.tell(held, done("", false));
        self.daemon
            .expect("GET /v1/sessions/")
            .reply(json!({"ok": false}));
        decision
    }
}

fn prompt_command(daemon: &Stub) -> Command {
    let mut command = daemon.command();
    command.args(["prompt", "land it"]);
    command
}

/// Ask one question during a turn without a terminal. Returns the posted
/// decision and stderr.
fn answer(flags: &[&str], person_required: bool) -> (Value, String) {
    let daemon = Stub::start();
    let mut command = prompt_command(&daemon);
    let daemon = thread::spawn(move || {
        let mut turn = Turn::accept(daemon);
        turn.ask(&[(FIRST, "land_pr", person_required)]);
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

    let daemon = Stub::start();
    let (mut terminal, theirs) = Terminal::open();
    let mut command = prompt_command(&daemon)
        .stdin(theirs.try_clone().unwrap())
        .stderr(theirs)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut turn = Turn::accept(daemon);

    turn.ask(&[(FIRST, "land_pr", true)]);
    assert!(terminal.wait_for(CHOICES).contains("'land_pr' wants"));
    // Somebody starts to answer, but the ten minutes are over.
    terminal.keys.write_all(b"a").unwrap();
    terminal.wait_for("a");
    turn.ask(&[]);
    terminal.wait_for("'land_pr' no longer waits for an answer");
    turn.ask(&[(SECOND, "stop_run", true)]);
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
