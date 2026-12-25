//! `ocean-rs prompt` runs its turn once and prints the answer, whatever happens
//! to the connection and to the daemon.

mod stub;

use std::{
    process::{Output, Stdio},
    thread,
    time::Duration,
};

use ocean_core::NOBODY_CAN_APPROVE;
use serde_json::{json, Value};
use stub::{accepted, done, message, session, Stub};

/// Run a prompt against what `answers` says. The stub is up to it.
fn prompt<T: Send>(answers: impl FnOnce(Stub) -> T + Send) -> (Output, T) {
    prompt_with(&[], answers)
}

fn prompt_with<T: Send>(flags: &[&str], answers: impl FnOnce(Stub) -> T + Send) -> (Output, T) {
    let daemon = Stub::start();
    let mut command = daemon.command();
    command.args(["prompt", "do", "it"]).args(flags);
    command.stdin(Stdio::null());
    thread::scope(|scope| {
        let daemon = scope.spawn(|| answers(daemon));
        let output = command.output().unwrap();
        (output, daemon.join().unwrap())
    })
}

fn printed(output: &Output) -> (&str, &str) {
    let text = |bytes| std::str::from_utf8(bytes).unwrap();
    (text(&output.stdout), text(&output.stderr))
}

/// Take the first request for news, which comes without a `rev`.
fn end(daemon: &Stub, turn: &Value, fields: Value) {
    let line = format!(
        "GET /v1/messages/{}?wait=50",
        turn["message_id"].as_str().unwrap()
    );
    daemon.expect(&line).reply(message(turn, "end", fields));
}

fn no_session(daemon: &Stub) {
    daemon
        .expect("GET /v1/sessions/")
        .reply(json!({"ok": false}));
}

#[test]
fn a_turn_whose_answer_got_lost_is_sent_again_and_runs_once() {
    let (output, (first, second)) = prompt(|daemon| {
        // The daemon has the turn, but nobody hears of it.
        let first = daemon.turn().body;
        let again = daemon.turn();
        let second = again.body.clone();
        let mut repeated = accepted(&second);
        repeated["repeated"] = json!(true);
        again.reply(repeated);
        end(&daemon, &second, done("the answer\n", false));
        no_session(&daemon);
        (first, second)
    });
    let (stdout, stderr) = printed(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stdout, "the answer\n");
    assert!(stderr.contains("trying again (2 of 5)"), "{stderr}");
    assert!(
        stderr.contains("[ocean-rs: ok=true wall=12ms code=0 stop_reason=completed"),
        "{stderr}"
    );
    assert_eq!(first, second, "one id stands for one request");
    assert!(first["message_id"].is_string() && first["session_id"].is_string());
    assert_eq!(first["prompt"], "do it");
    assert_eq!(first["client_type"], "cli");
    assert_eq!(first["on_restart"], "resume");
    assert_eq!(first["create_if_missing"], true);
}

#[test]
fn a_restart_during_the_turn_is_waited_out() {
    let (output, ()) = prompt(|daemon| {
        let request = daemon.turn();
        let turn = request.body.clone();
        request.reply(accepted(&turn));
        end(&daemon, &turn, json!({}));
        // It holds the next request, dies with it, and is away for a while.
        let held = daemon.next();
        assert!(held.line.ends_with("&after=end"), "{}", held.line);
        let address = daemon.address;
        drop((held, daemon));
        thread::sleep(Duration::from_millis(1500));
        let daemon = Stub::at(address);
        let held = daemon.next();
        assert!(held.line.ends_with("&after=end"), "{}", held.line);
        held.reply(message(
            &turn,
            "resumed",
            done("after the restart\n", false),
        ));
        no_session(&daemon);
    });
    let (stdout, stderr) = printed(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stdout, "after the restart\n");
}

#[test]
fn a_long_answer_and_the_steps_come_from_the_session() {
    let (output, ()) = prompt(|daemon| {
        let request = daemon.turn();
        let turn = request.body.clone();
        request.reply(accepted(&turn));
        end(&daemon, &turn, done("the end\n", true));
        let transcript = json!([
            {"role": "user", "timestamp_ms": 90, "text": "do it"},
            {"role": "assistant", "timestamp_ms": 110, "text": "the beginning and"},
            {"role": "assistant", "timestamp_ms": 190, "text": "the end\n"},
        ]);
        let steps = json!([
            {"kind": "call", "tool_call_id": "1", "tool_name": "bash", "arguments": {"command": "ls"}},
            {"kind": "result", "tool_call_id": "1", "tool_name": "bash", "is_error": false},
        ]);
        daemon
            .expect("GET /v1/sessions/")
            .reply(session(&turn, transcript, steps));
    });
    let (stdout, stderr) = printed(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stdout, "the beginning and\nthe end\n");
    assert!(
        stderr.contains("→ bash({\"command\":\"ls\"})\n← bash ok\n"),
        "{stderr}"
    );
}

#[test]
fn a_failed_turn_fails_the_command() {
    let (output, ()) = prompt(|daemon| {
        let request = daemon.turn();
        let turn = request.body.clone();
        request.reply(accepted(&turn));
        let interrupted = json!({"state": "interrupted", "reason": "daemon_restarted"});
        end(&daemon, &turn, interrupted);
        no_session(&daemon);
    });
    let (_, stderr) = printed(&output);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("daemon reported error: daemon_restarted"));
}

/// What a restart left undone must not pass for finished work.
#[test]
fn a_resumed_turn_that_was_denied_its_calls_fails_when_they_were_allowed() {
    let denied = format!("{NOBODY_CAN_APPROVE}: Ocean continues this turn by itself");
    for (flags, attempt, answer, code) in [
        (&["--yolo"][..], 2, Some(denied.as_str()), 1),
        (&[], 2, Some(&denied), 0),
        // Nobody can rule it out.
        (&["--yolo"], 2, None, 1),
        (&["--yolo"], 2, Some("wrote 3 lines"), 0),
        (&["--yolo"], 1, Some("wrote 3 lines"), 0),
    ] {
        let case = format!("{flags:?} {attempt} {answer:?}");
        let (output, ()) = prompt_with(flags, |daemon| {
            let request = daemon.turn();
            let turn = request.body.clone();
            request.reply(accepted(&turn));
            let mut end_of_turn = done("what is left\n", false);
            end_of_turn["attempt"] = json!(attempt);
            end(&daemon, &turn, end_of_turn);
            let Some(answer) = answer else {
                return no_session(&daemon);
            };
            let step = json!({
                "kind": "result", "tool_call_id": "1", "tool_name": "write",
                "is_error": answer == denied, "text": answer,
            });
            daemon
                .expect("GET /v1/sessions/")
                .reply(session(&turn, json!([]), json!([step])));
        });
        let (stdout, stderr) = printed(&output);
        assert_eq!(output.status.code(), Some(code), "{case}: {stderr}");
        assert_eq!(stdout, "what is left\n", "{case}");
        let told = attempt == 2 && answer != Some("wrote 3 lines");
        assert_eq!(stderr.contains("a restart of Ocean"), told, "{case}");
        assert!(stderr.contains(&format!(" code={code} ")), "{stderr}");
    }
}

#[test]
fn an_older_daemon_gets_no_turn() {
    let (output, ()) = prompt(|daemon| {
        let health = json!({"ok": true, "session_messages": 2});
        daemon.expect("GET /health").reply(health);
    });
    let (_, stderr) = printed(&output);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("too old"), "{stderr}");
}

/// Without this a stopped command would leave its turn running.
#[cfg(unix)]
#[test]
fn a_command_that_is_stopped_stops_its_turn() {
    for (signal, code) in [(libc::SIGINT, 130), (libc::SIGTERM, 143)] {
        let daemon = Stub::start();
        let mut command = daemon.command();
        command.args(["prompt", "do", "it"]).stdin(Stdio::null());
        let mut command = command.stderr(Stdio::null()).spawn().unwrap();
        let request = daemon.turn();
        let turn = request.body.clone();
        request.reply(accepted(&turn));
        let held = daemon.expect("GET /v1/messages/");
        // SAFETY: the command is a child that nobody waited for yet.
        let sent = unsafe { libc::kill(command.id() as libc::pid_t, signal) };
        assert_eq!(sent, 0);
        let id = turn["message_id"].as_str().unwrap();
        daemon
            .expect(&format!("POST /v1/requests/{id}/cancel"))
            .reply(json!({"ok": true}));
        assert_eq!(command.wait().unwrap().code(), Some(code));
        drop(held);
    }
}

/// `nohup` starts a command so that it goes on when its terminal closes.
#[cfg(unix)]
#[test]
fn a_signal_that_the_command_was_started_to_ignore_stops_nothing() {
    use std::os::unix::process::CommandExt;

    for signal in [libc::SIGHUP, libc::SIGINT] {
        let daemon = Stub::start();
        let mut command = daemon.command();
        command.args(["prompt", "do", "it"]).stdin(Stdio::null());
        // SAFETY: signal() may be called between fork and exec.
        unsafe {
            command.pre_exec(move || {
                libc::signal(signal, libc::SIG_IGN);
                Ok(())
            });
        }
        let command = command.stdout(Stdio::piped()).spawn().unwrap();
        let request = daemon.turn();
        let turn = request.body.clone();
        request.reply(accepted(&turn));
        let mut held = daemon.expect("GET /v1/messages/");
        // SAFETY: the command is a child that nobody waited for yet.
        let sent = unsafe { libc::kill(command.id() as libc::pid_t, signal) };
        assert_eq!(sent, 0);
        for rev in ["a", "b", "c"] {
            held.reply(message(&turn, rev, json!({})));
            held = daemon.expect("GET /v1/messages/");
        }
        held.reply(message(&turn, "end", done("the answer\n", false)));
        no_session(&daemon);
        let output = command.wait_with_output().unwrap();
        assert!(output.status.success(), "{:?}", output.status);
        assert_eq!(output.stdout, b"the answer\n");
    }
}
