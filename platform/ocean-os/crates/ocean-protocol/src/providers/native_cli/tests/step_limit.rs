//! A native run ends where its turn has to end, and says how. Shell scripts stand in for
//! the programs.
#![cfg(unix)]

use super::*;
use crate::native_run::NativeStepState::{Ok as Done, Unfinished};
use futures::StreamExt;
use std::{fs, os::unix::fs::PermissionsExt, time::Instant};

const GROK_HELP: &str =
    include_str!("../../../../../ocean-providers/tests/fixtures/grok_1.0.116_help.txt");

/// Shell functions `tool <number>` and `ends <number>`.
const GROK: &str = r#"
tool() { printf '{"type":"tool_call","toolCallId":"%s","toolName":"read_file","rawInput":{"path":"f"}}\n' "$1"; }
ends() { printf '{"type":"tool_call_update","toolCallId":"%s","status":"completed"}\n' "$1"; }
says() { printf '{"type":"text","data":"%s"}\n' "$1"; }
"#;
const CURSOR: &str = r#"
tool() { printf '{"type":"tool_call","subtype":"started","call_id":"%s","tool_call":{"readToolCall":{"args":{"path":"f"}}}}\n' "$1"; }
ends() { printf '{"type":"tool_call","subtype":"completed","call_id":"%s","tool_call":{"readToolCall":{"result":{"success":{}}}}}\n' "$1"; }
"#;
/// It tells of a tool that took no time only once.
const ANTIGRAVITY: &str = r#"
tool() { :; }
ends() { printf '{"event":"step_update","step_update":{"step_index":%s,"step_type":"tool","tool_name":"view_file","state":"DONE","tool_info":{}}}\n' "$1"; }
says() { printf '{"event":"step_update","step_update":{"step_index":999,"step_type":"agent_response","state":"DONE","text_delta":"%s"}}\n' "$1"; }
"#;
const NINETY: &str = "i=0; while [ $i -lt 90 ]; do i=$((i+1)); tool $i; ends $i; done";

struct Ran {
    answer: Result<AssistantMessage>,
    run: NativeRun,
    folder: tempfile::TempDir,
}

/// Runs `script` as `provider` in a turn with this limit.
async fn ran(provider: &str, script: &str, steps: Option<u32>) -> Ran {
    let _spawn = SPAWN_LOCK.lock().await;
    let folder = tempfile::tempdir().unwrap();
    let cwd = folder.path().canonicalize().unwrap();
    let cli = cwd.join("cli");
    let script = format!("#!/bin/sh\n[ \"$1\" = --version ] && exit\ncat >/dev/null\n{script}\n");
    fs::write(&cli, script).unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let log = NativeRunLog::default();
    let options = StreamOptions {
        native_cli_authorized: true,
        native_cli_cwd: Some(cwd),
        native_cli_steps: steps,
        native_run: Some(log.clone()),
        ..Default::default()
    };
    let model = Model::openai_compat(provider, "auto", "", 100, 100);
    let installed = |_: &str| Ok((cli, None));
    let events = stream_with_executable(&model, &Context::default(), &options, installed);
    let mut last = events.unwrap().collect::<Vec<_>>();
    let last = tokio::time::timeout(Duration::from_secs(60), &mut last).await;
    let answer = match last.expect("the run ends").pop().unwrap() {
        Ok(AssistantMessageEvent::Done { message, .. }) => Ok(message),
        Err(error) => Err(error),
        Ok(other) => panic!("no end: {other:?}"),
    };
    Ran {
        answer,
        run: *log.read().unwrap(),
        folder,
    }
}

fn states(run: &NativeRun) -> Vec<crate::native_run::NativeStepState> {
    run.steps.iter().map(|step| step.state).collect()
}

async fn is_gone(pid: i32) -> bool {
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(10) {
        // SAFETY: signal 0 only asks whether the process is there.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn a_run_stops_at_the_limit_of_its_turn_with_all_that_it_started() {
    for (provider, functions) in [
        ("grok", GROK),
        ("cursor", CURSOR),
        ("antigravity", ANTIGRAVITY),
    ] {
        // Only being stopped ends this program and the one that it left behind.
        let script = format!("{functions}\nsleep 300 & echo $! > child\n{NINETY}\nsleep 300");
        let Ran {
            answer,
            run,
            folder,
        } = ran(provider, &script, Some(80)).await;
        assert_eq!(answer.unwrap().native_run.as_deref(), Some(&run));
        assert_eq!(run.end, NativeRunEnd::MaxTurns, "{provider}");
        assert_eq!(states(&run), [Done; 80], "{provider}");
        assert_eq!(run.steps_taken(), 80, "{provider}");
        assert_eq!((run.exit_code, run.signal), (None, None), "{provider}");
        let child = fs::read_to_string(folder.path().join("child")).unwrap();
        assert!(is_gone(child.trim().parse().unwrap()).await, "{provider}");
    }
}

#[tokio::test]
async fn a_run_without_a_limit_takes_as_many_steps_as_it_needs() {
    let end = r#"says Fixed; echo '{"type":"end","stopReason":"end_turn"}'"#;
    let script = format!("{GROK}\n{NINETY}\n{end}");
    let ran = ran("grok", &script, None).await;
    assert_eq!(ran.answer.unwrap().content, [Content::text("Fixed")]);
    assert_eq!(ran.run.end, NativeRunEnd::Finished);
    assert_eq!((ran.run.steps.len(), ran.run.steps_taken()), (90, 91));
}

#[tokio::test]
async fn the_last_step_of_the_limit_may_end_but_no_other_one_begins() {
    let script = format!("{GROK}\nsays Reading; tool 1; sleep 1; ends 1; sleep 300");
    let one = ran("grok", &script, Some(1)).await;
    assert_eq!(states(&one.run), [Done]);
    assert_eq!(one.answer.unwrap().content, [Content::text("Reading")]);

    // The program had started the third one by itself, so the record has it.
    let script = format!("{GROK}\ntool 1; tool 2; tool 3; sleep 300");
    let three = ran("grok", &script, Some(2)).await;
    assert_eq!(states(&three.run), [Unfinished; 3]);
    assert_eq!(three.run.end, NativeRunEnd::MaxTurns);
}

#[tokio::test]
async fn a_program_that_stops_at_its_own_limit_has_not_failed() {
    let grok = r#"echo '{"type":"max_turns_reached"}'
        echo '{"type":"end","stopReason":"max_turn_requests","usage":{"input_tokens":3}}'"#;
    let cursor = r#"echo '{"type":"result","subtype":"error_max_turns","is_error":true}'"#;
    for (provider, functions, end) in [("grok", GROK, grok), ("cursor", CURSOR, cursor)] {
        let script = format!("{functions}\ntool 1; ends 1\n{end}\nexit 1");
        let ran = ran(provider, &script, None).await;
        assert!(ran.answer.is_ok(), "{provider}: {:?}", ran.answer);
        assert_eq!(ran.run.end, NativeRunEnd::MaxTurns, "{provider}");
        assert_eq!(ran.run.steps_taken(), 1, "{provider}");
    }
}

#[tokio::test]
async fn an_answer_without_a_closing_event_counts_and_says_so() {
    let script = format!("{GROK}\ntool 1; ends 1; says Fixed");
    let answered = ran("grok", &script, None).await;
    assert_eq!(answered.answer.unwrap().content, [Content::text("Fixed")]);
    assert_eq!(answered.run.end, NativeRunEnd::NoClosingEvent);
    assert_eq!(answered.run.steps_taken(), 2);

    for (provider, script) in [
        // It only said what it was about to do.
        ("grok", format!("{GROK}\nsays Reading; tool 1; ends 1")),
        ("grok", format!("{GROK}\nsays Fixed; exit 3")),
        (
            "antigravity",
            format!("{ANTIGRAVITY}\nsays 'Quota exhausted'"),
        ),
    ] {
        let failed = ran(provider, &script, None).await;
        assert!(failed.answer.is_err(), "{script}");
        assert_eq!(failed.run.end, NativeRunEnd::Failed, "{script}");
    }
}

#[test]
fn the_program_hears_of_the_limit_only_if_its_help_names_one() {
    let sent = |help: Option<&str>, steps| {
        let abilities = help.map(|help| NativeAbilities::from_help(None, help).unwrap());
        let cwd = Path::new("/tmp");
        args("grok", "auto", None, steps, cwd, "/p", abilities.as_ref()).unwrap()
    };
    let limited = sent(Some(GROK_HELP), Some(80));
    assert!(limited.windows(2).any(|pair| pair == ["--max-turns", "80"]));
    let old = GROK_HELP.replace("--max-turns", "--most-turns");
    for others in [
        sent(Some(GROK_HELP), None),
        sent(None, Some(80)),
        sent(Some(&old), Some(80)),
    ] {
        assert!(!others.iter().any(|arg| arg == "--max-turns"));
    }
}
