//! What a hook can say, and what comes of it. The rules are those of Claude Code.
#![cfg(unix)]

mod common;

use std::{path::Path, time::Duration};

use common::{bash, ends, payload, shell};
use ocean_hooks::{
    payload::{News, Outcome, Source, ToolUse, Trigger},
    run, try_out, HookCommand, HookEvent, HooksConfig, OnFailure, RunResult, Verdict,
};
use serde_json::{json, Value};

const NOTHING: Vec<String> = Vec::new();

fn before(call: ToolUse) -> News {
    News::PreToolUse { call }
}

/// A `bash` call that nobody objects to by itself.
fn listing() -> News {
    before(bash(json!({"command": "ls"})))
}

fn after() -> News {
    News::PostToolUse {
        call: bash(json!({"command": "ls"})),
        tool_response: json!({"stdout": "a"}),
        duration_ms: 1,
    }
}

fn stop() -> News {
    News::Stop {
        stop_hook_active: false,
        last_assistant_message: "Done.".into(),
        duration_ms: 1,
    }
}

fn prompt() -> News {
    News::UserPromptSubmit {
        prompt: "hello".into(),
    }
}

async fn ask_all(hooks: Vec<HookCommand>, news: News) -> Verdict {
    let config = HooksConfig::from([(news.event(), hooks)]);
    let folder = tempfile::tempdir().unwrap();
    run(&config, &payload(news, folder.path())).await
}

async fn ask(script: &str, news: News) -> Verdict {
    let hook = HookCommand {
        name: Some("check".into()),
        ..shell(script)
    };
    ask_all(vec![hook], news).await
}

/// A script that prints `answer`.
fn says(answer: Value) -> String {
    format!("cat > /dev/null; echo '{answer}'")
}

#[tokio::test]
async fn exit_code_two_or_json_stops_the_action() {
    let blocked = |reason: &str| Some(format!("hook `check`: {reason}"));
    for (script, reason) in [
        ("echo no >&2; exit 2".to_owned(), "no"),
        (says(json!({"decision": "block", "reason": "no"})), "no"),
        (
            says(json!({"hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": "not here"
            }})),
            "not here",
        ),
        (
            says(json!({"continue": false, "stopReason": "enough"})),
            "enough",
        ),
        // JSON does not weaken the exit code, but it can say why.
        (
            format!(
                "{}; echo no >&2; exit 2",
                says(json!({"hookSpecificOutput": {"permissionDecision": "allow"}}))
            ),
            "no",
        ),
        (
            format!(
                "{}; echo no >&2; exit 2",
                says(json!({"decision": "block", "reason": "because"}))
            ),
            "because",
        ),
        ("echo '{broken}'; echo no >&2; exit 2".into(), "no"),
        // Another exit code is no answer, but the JSON is one.
        (
            format!(
                "{}; exit 1",
                says(json!({"decision": "block", "reason": "no"}))
            ),
            "no",
        ),
    ] {
        for news in [listing(), prompt()] {
            let verdict = ask(&script, news).await;
            assert_eq!(verdict.block, blocked(reason), "{script}");
        }
        let compact = News::PreCompact {
            trigger: Trigger::Manual,
        };
        if !script.contains("stopReason") {
            assert_eq!(ask(&script, compact).await.block, blocked(reason));
        }
    }
    let silent = ask("exit 2", listing()).await;
    assert_eq!(silent.block.unwrap(), "hook `check` gave no reason");
}

#[tokio::test]
async fn a_failure_lets_the_action_go_on_unless_the_owner_says_otherwise() {
    for (script, what, printed) in [
        (
            "echo a secret >&2; exit 1",
            "exited with status 1",
            ": a secret",
        ),
        ("echo '{\"decision\": 5}'", "no answer", ": "),
        ("echo '{\"decision\": \"maybe\"}'", "no answer", ": "),
        // More than one object, or less than one.
        (
            "echo '{\"decision\": \"block\"}'; echo checked",
            "no answer",
            ": ",
        ),
        ("echo '{\"decision\": \"block\"},'", "no answer", ": "),
        (
            "echo '{\"decision\": \"block\", \"reason\": \"no\"'",
            "no answer",
            ": ",
        ),
        (
            "echo checking; echo '{\"decision\": \"block\"}'",
            "no answer",
            ": ",
        ),
        (
            "printf '{\"decision\": \"block\", \"reason\": \"%01100000d\"}' 0",
            "no answer",
            ": ",
        ),
        ("sleep 60", "timed out after 1s", ""),
        ("kill -9 $$", "ended by a signal: 9", ""),
    ] {
        for on_failure in [OnFailure::Continue, OnFailure::Block] {
            let hook = HookCommand {
                timeout_secs: 1,
                name: Some("check".into()),
                on_failure,
                ..shell(script)
            };
            let verdict = ask_all(vec![hook], listing()).await;
            let [report] = &verdict.reports[..] else {
                panic!("{verdict:?}");
            };
            let [ran] = &verdict.runs[..] else {
                panic!("{verdict:?}");
            };
            let failure = ran.failure.as_deref().unwrap();
            assert!(failure.contains(what), "{failure}");
            // Only the owner reads what the program printed.
            let public = format!("hook `check` failed: {failure}");
            assert!(
                report.starts_with(&format!("{public}{printed}")),
                "{report}"
            );
            let notice = ran.notice().unwrap();
            if on_failure == OnFailure::Block {
                assert_eq!(verdict.block, Some(public));
                assert_eq!(ran.result, RunResult::Blocked);
                assert_eq!(notice, format!("Hook `check` stopped Bash: {failure}"));
            } else {
                assert_eq!(verdict.block, None);
                assert_eq!(ran.result, RunResult::Failed);
                let expected = format!("Hook `check` for PreToolUse failed: {failure}");
                assert_eq!(notice, expected);
            }
        }
    }
    let missing = HookCommand {
        on_failure: OnFailure::Block,
        ..HookCommand::new("/nowhere/at/all")
    };
    let verdict = ask_all(vec![missing], listing()).await;
    // It has no name, and its command is not for everybody.
    assert_eq!(
        verdict.block.unwrap(),
        "hook `PreToolUse#1` failed: it did not start"
    );
    // With `block`, only a clean end can let the action go on.
    let allows = HookCommand {
        on_failure: OnFailure::Block,
        ..shell(&format!("{}; exit 1", says(json!({"reason": "fine"}))))
    };
    assert!(ask_all(vec![allows], listing()).await.block.is_some());
}

#[tokio::test]
async fn a_hook_asks_for_a_person_and_allows_nothing() {
    let decide = |decision: &str| {
        says(json!({"hookSpecificOutput": {
            "permissionDecision": decision,
            "permissionDecisionReason": "look",
            "updatedInput": {"command": "true"}
        }}))
    };
    for decision in ["ask", "defer"] {
        let verdict = ask(&decide(decision), listing()).await;
        assert_eq!(verdict.block, None);
        assert_eq!(verdict.ask.as_deref(), Some("hook `check`: look"));
        assert!(verdict.reports[0].contains("`updatedInput`"));
    }
    let verdict = ask(&decide("allow"), listing()).await;
    assert_eq!((verdict.block, verdict.ask), (None, None));
    assert_eq!(verdict.reports.len(), 2, "{:?}", verdict.reports);
    assert!(verdict.reports[1].contains("only a person"));
}

#[tokio::test]
async fn what_the_model_should_know_comes_from_json_or_from_plain_text() {
    let json = says(json!({"hookSpecificOutput": {"additionalContext": "on main"}}));
    let start = News::SessionStart {
        source: Source::Startup,
    };
    for news in [start.clone(), prompt(), listing(), after()] {
        assert_eq!(ask(&json, news).await.context, ["on main"]);
    }
    for (news, taken) in [(start, true), (prompt(), true), (listing(), false)] {
        let context = ask("echo on main", news).await.context;
        assert_eq!(context.len(), usize::from(taken));
    }
    let lines = ask("echo on main; echo '{x}'", prompt()).await;
    assert_eq!(
        (lines.context, lines.reports),
        (vec!["on main\n{x}".into()], NOTHING)
    );
    let long = ask("printf 'ü%.0s' $(seq 9000)", prompt()).await;
    let context = &long.context[0];
    assert!(context.len() < 8200 && context.ends_with("ü [cut]"));
}

#[tokio::test]
async fn a_stop_hook_keeps_the_model_at_work_with_its_own_words() {
    for script in [
        says(json!({"decision": "block", "reason": "test it"})),
        says(json!({"hookSpecificOutput": {"additionalContext": "test it"}})),
        "echo test it >&2; exit 2".into(),
    ] {
        let verdict = ask(&script, stop()).await;
        assert_eq!(verdict.block.as_deref(), Some("test it"), "{script}");
        assert_eq!(verdict.context, NOTHING);
    }
    for script in [
        says(json!({"decision": "block", "reason": " "})),
        says(json!({"decision": "block", "reason": "go", "continue": false})),
        format!("{}; echo go >&2; exit 2", says(json!({"continue": false}))),
        "exit 2".into(),
        "echo go".into(),
    ] {
        assert_eq!(ask(&script, stop()).await.block, None, "{script}");
    }
    let long = ask("printf '%09000d' 0 >&2; exit 2", listing()).await;
    assert!(long.block.unwrap().ends_with("[cut]"));
    let long = says(json!({"decision": "block", "reason": "x".repeat(9000)}));
    assert_eq!(ask(&long, stop()).await.block.unwrap().len(), 9000);
}

#[tokio::test]
async fn a_stop_hook_without_its_script_fails_and_one_that_names_a_missing_file_does_not() {
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name).display().to_string();
    let hook = |script: &str, more: &str| HookCommand {
        args: vec![path(script), more.into()],
        ..HookCommand::new("/bin/sh")
    };

    // Not every shell ends with 2 then, so each message also comes from a script.
    let lost = ask_all(vec![hook("nowhere.sh", "")], stop()).await;
    assert_eq!((lost.block, lost.runs[0].result), (None, RunResult::Failed));
    let script = path("check.sh");
    for message in [
        format!("sh: 0: cannot open {script}: No such file"),
        format!("sh: 0: Can't open {script}"),
        format!("python3: can't open file '{script}': [Errno 2] No such file or directory"),
        format!("Can't open perl script \"{script}\": No such file or directory"),
    ] {
        let text = format!("cat >&2 <<'END'\n{message}\nEND\nexit 2\n");
        std::fs::write(&script, text).unwrap();
        let verdict = ask_all(vec![hook("check.sh", "")], stop()).await;
        assert_eq!(verdict.block, None, "{message}");
        assert_eq!(verdict.runs[0].result, RunResult::Failed, "{message}");
    }
    // A line for a shell can use the same words for what it wants done.
    let line = "echo 'cannot open report.md: write it first' >&2; exit 2";
    let verdict = ask(line, stop()).await;
    assert_eq!(
        verdict.block.as_deref(),
        Some("cannot open report.md: write it first")
    );

    for message in [
        "1 test failed\nENOENT: no such file or directory, open fixtures/a.json\nFix it first."
            .to_owned(),
        "ls: fixtures/a.json: No such file or directory".into(),
        format!("{script}: 3: cannot open fixtures/a.json: No such file"),
        format!("1 test failed\ncannot open {script}: No such file"),
    ] {
        let text = format!("cat >&2 <<'END'\n{message}\nEND\nexit 2\n");
        std::fs::write(&script, text).unwrap();
        let verdict = ask_all(vec![hook("check.sh", "fixtures")], stop()).await;
        assert_eq!(verdict.block, Some(message));
    }
}

/// A test suite may decide whether the turn can end.
#[tokio::test]
async fn a_stop_hook_gets_every_variable_and_may_leave_a_program_running() {
    std::env::set_var("OCEAN_HOOKS_TEST_STOP", "whole");
    let folder = tempfile::tempdir().unwrap();
    let left = folder.path().join("left");
    let script = format!(
        "sleep 60 > /dev/null 2>&1 & echo $! > {}; echo $OCEAN_HOOKS_TEST_STOP >&2; exit 2",
        left.display()
    );
    let verdict = ask(&script, stop()).await;
    assert_eq!(verdict.block.as_deref(), Some("whole"));
    let pid = std::fs::read_to_string(&left).unwrap();
    assert!(common::runs(pid.trim()));
    let kill = std::process::Command::new("kill").arg(pid.trim()).status();
    assert!(kill.unwrap().success());
}

#[tokio::test]
async fn hooks_run_side_by_side_and_the_first_in_the_file_gives_the_reason() {
    let folder = tempfile::tempdir().unwrap();
    // The first one ends last.
    let first = folder.path().join("second-is-done");
    let first = format!(
        "until [ -e {0} ]; do sleep 0.02; done; echo first >&2; exit 2",
        first.display()
    );
    let second = format!(
        "echo second >&2; touch {}; exit 2",
        folder.path().join("second-is-done").display()
    );
    let hooks = vec![shell(&first), shell(&second)];
    let hooks = hooks.into_iter().map(|hook| HookCommand {
        timeout_secs: 30,
        ..hook
    });
    let verdict = ask_all(hooks.collect(), listing()).await;
    assert_eq!(verdict.block.unwrap(), "hook `PreToolUse#1`: first");
}

#[tokio::test]
async fn every_run_is_noted_without_what_the_hook_is_or_prints() {
    let start = News::SessionStart {
        source: Source::Startup,
    };
    let compact = News::PreCompact {
        trigger: Trigger::Manual,
    };
    let ask = says(json!({"hookSpecificOutput": {
        "permissionDecision": "ask",
        "permissionDecisionReason": "canary"
    }}));
    let block = "echo canary >&2; exit 2";
    let end = News::TurnEnd {
        outcome: Outcome::Failed,
        duration_ms: 1,
    };
    for (script, news, subject, result, notice) in [
        ("echo canary", listing(), "Bash", RunResult::Passed, None),
        (&*ask, listing(), "Bash", RunResult::Asked, None),
        (
            block,
            listing(),
            "Bash",
            RunResult::Blocked,
            Some("Hook `PreToolUse#1` stopped Bash"),
        ),
        (
            block,
            prompt(),
            "",
            RunResult::Blocked,
            Some("Hook `UserPromptSubmit#1` stopped this message"),
        ),
        (
            block,
            compact,
            "manual",
            RunResult::Blocked,
            Some("Hook `PreCompact#1` stopped the summary"),
        ),
        (
            block,
            stop(),
            "",
            RunResult::Blocked,
            Some("Hook `Stop#1` asked the model to go on"),
        ),
        // There is nothing left to stop, or nothing that can be.
        (block, after(), "Bash", RunResult::Passed, None),
        (block, start, "startup", RunResult::Passed, None),
        (
            block,
            end,
            "failed",
            RunResult::Failed,
            Some("Hook `TurnEnd#1` for TurnEnd failed: it exited with status 2"),
        ),
    ] {
        let event = news.event();
        let verdict = ask_all(vec![shell(script)], news).await;
        let [ran] = &verdict.runs[..] else {
            panic!("{verdict:?}");
        };
        assert_eq!((ran.event, ran.result), (event, result), "{script}");
        assert_eq!(ran.subject.as_deref().unwrap_or_default(), subject);
        assert_eq!(ran.notice().as_deref(), notice);
        let written = serde_json::to_string(ran).unwrap();
        for private in ["canary", "/bin/sh"] {
            assert!(!written.contains(private), "{written}");
        }
    }
    let skipped = HookCommand {
        matches: vec!["Edit".into()],
        ..shell("exit 2")
    };
    assert_eq!(ask_all(vec![skipped], listing()).await, Verdict::default());
}

#[tokio::test]
async fn trying_a_hook_runs_it_whatever_its_filters_say() {
    let folder = tempfile::tempdir().unwrap();
    let hook = HookCommand {
        matches: vec!["Edit".into()],
        enabled: false,
        ..shell("echo out; echo no >&2; exit 2")
    };
    let payload = payload(listing(), folder.path());
    let (finished, verdict) = try_out("mine".into(), &hook, &payload).await;
    let finished = finished.unwrap();
    assert_eq!((&*finished.stdout, &*finished.stderr), ("out\n", "no\n"));
    assert_eq!(finished.status.code(), Some(2));
    assert_eq!(verdict.block.as_deref(), Some("hook `mine`: no"));
}

#[tokio::test]
async fn an_answer_counts_although_a_program_is_left_behind() {
    let folder = tempfile::tempdir().unwrap();
    let left = folder.path().join("left");
    let script = format!(
        "sleep 60 & echo $! > {}; echo no >&2; exit 2",
        left.display()
    );
    let verdict = tokio::time::timeout(Duration::from_secs(30), ask(&script, listing()));
    assert_eq!(verdict.await.unwrap().block.unwrap(), "hook `check`: no");
    ends(&left).await;
}

#[tokio::test]
async fn a_hook_that_nobody_waits_for_any_more_ends() {
    let folder = tempfile::tempdir().unwrap();
    let pid = folder.path().join("pid");
    let script = format!("sleep 60 & echo $! > {}; wait", pid.display());
    let waiting = ask(&script, listing());
    let started = async {
        while !std::fs::read_to_string(&pid).is_ok_and(|text| text.ends_with('\n')) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        verdict = waiting => panic!("{verdict:?}"),
        () = tokio::time::sleep(Duration::from_secs(30)) => panic!("it did not start"),
        () = started => {}
    }
    ends(&pid).await;
}

#[tokio::test]
async fn a_match_is_read_as_claude_code_reads_it() {
    let named = |tool_name: &str, own_name: &str| {
        before(ToolUse {
            tool_name: tool_name.into(),
            own_name: own_name.into(),
            ..bash(json!({}))
        })
    };
    let edit = named("Edit", "hashline_edit");
    let mcp = named("mcp__notes__write", "mcp__notes__write");
    for (pattern, on_edit, on_mcp) in [
        ("*", true, true),
        ("", true, true),
        ("Edit", true, false),
        ("hashline_edit", true, false),
        ("Write | Edit", true, false),
        ("Write,Edit", true, false),
        ("edit", false, false),
        ("mcp__notes", false, false),
        ("mcp__notes__.*", false, true),
        ("^Ed", true, false),
        ("^(Edit|mcp__.*)$", true, true),
    ] {
        for (news, expected) in [(&edit, on_edit), (&mcp, on_mcp)] {
            let hook = HookCommand {
                matches: vec!["Never".into(), pattern.into()],
                ..shell("exit 2")
            };
            let ran = ask_all(vec![hook], news.clone()).await.block.is_some();
            assert_eq!(ran, expected, "{pattern:?} on {news:?}");
        }
    }
}

#[tokio::test]
async fn a_folder_counts_by_any_of_its_names() {
    let home = tempfile::tempdir().unwrap();
    let real = home.path().join("app");
    let link = home.path().join("link");
    std::fs::create_dir_all(real.join("src")).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let runs_in = async |project: &Path, cwd: &Path| {
        let hook = HookCommand {
            projects: vec![project.display().to_string()],
            ..shell("exit 2")
        };
        let config = HooksConfig::from([(HookEvent::PreToolUse, vec![hook])]);
        run(&config, &payload(listing(), cwd)).await.block.is_some()
    };
    assert!(runs_in(&real, &real).await);
    assert!(runs_in(&real, &link.join("src")).await);
    assert!(runs_in(&link, &real.join("src")).await);
    assert!(!runs_in(&real, home.path()).await);
    assert!(!runs_in(&real, &home.path().join("app-two")).await);
    let removed = home.path().join("removed");
    assert!(runs_in(&removed, &removed.join("src")).await);
}

/// <https://code.claude.com/docs/en/hooks#how-a-hook-resolves>, word for word.
const BLOCK_RM: &str = r#"#!/bin/bash
# .claude/hooks/block-rm.sh

# Deny the tool call if jq can't read the input.
# A missing command becomes an empty string, so the script makes no decision.
COMMAND=$(jq -er '.tool_input.command // ""') || {
  echo '{"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "Hook could not read its input"}}'
  exit 0
}

if echo "$COMMAND" | grep -q 'rm -rf'; then
  jq -n '{
    hookSpecificOutput: {
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
      permissionDecisionReason: "Destructive command blocked by hook"
    }
  }'
else
  exit 0  # no decision; normal permission flow applies
fi
"#;

#[tokio::test]
async fn the_published_example_works_unchanged() {
    if std::process::Command::new("jq").arg("-V").output().is_err() {
        eprintln!("not checked: the example needs jq");
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let script = folder.path().join("block-rm.sh");
    std::fs::write(&script, BLOCK_RM).unwrap();
    let hook = HookCommand {
        name: Some("block-rm".into()),
        args: vec![script.display().to_string()],
        matches: vec!["Bash".into()],
        on_failure: OnFailure::Block,
        ..HookCommand::new("bash")
    };
    let command = |command: &str| before(bash(json!({"command": command})));
    let verdict = ask_all(vec![hook.clone()], command("rm -rf /tmp/build")).await;
    assert_eq!(
        verdict.block.unwrap(),
        "hook `block-rm`: Destructive command blocked by hook"
    );
    let verdict = ask_all(vec![hook], command("rm file.txt")).await;
    assert_eq!((verdict.block, verdict.reports), (None, NOTHING));
}

#[tokio::test]
async fn a_payload_has_the_fields_of_its_event_at_the_top() {
    let folder = tempfile::tempdir().unwrap();
    let mut told = payload(after(), folder.path());
    told.about.permission_mode = Some("bypassPermissions".into());
    let written = serde_json::to_value(&told).unwrap();
    assert_eq!(
        written,
        json!({
            "version": 1,
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "ls"},
            "tool_use_id": "call",
            "tool_response": {"stdout": "a"},
            "duration_ms": 1,
            "cwd": folder.path(),
            "session_id": "session",
            "session_title": "Fix the build",
            "turn_id": "turn",
            "client_type": "tui",
            "kind": "chat",
            "model": "model",
            "permission_mode": "bypassPermissions",
        })
    );
    let outcome = News::TurnEnd {
        outcome: Outcome::Completed,
        duration_ms: 1,
    };
    for event in HookEvent::ALL {
        // Each is sent under its own name.
        let news = match event {
            HookEvent::PostToolUse => after(),
            HookEvent::Stop => stop(),
            HookEvent::UserPromptSubmit => prompt(),
            HookEvent::PreToolUse => listing(),
            HookEvent::TurnEnd => outcome.clone(),
            _ => continue,
        };
        let written = serde_json::to_value(&news).unwrap();
        assert_eq!(written["hook_event_name"], event.as_str());
        assert_eq!(news.event(), event);
    }
}
