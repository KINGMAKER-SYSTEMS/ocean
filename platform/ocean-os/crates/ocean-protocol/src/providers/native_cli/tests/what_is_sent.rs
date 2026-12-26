//! What a program is started with, and what the record says of it. A shell script stands
//! in for the programs.
#![cfg(unix)]

use super::*;
use futures::StreamExt;
use std::{fs, os::unix::fs::PermissionsExt};

const AGY_HELP: &str =
    include_str!("../../../../../ocean-providers/tests/fixtures/agy_1.6.1_help.txt");

/// The arguments and the record of one run.
async fn started(
    (provider, model): (&str, &str),
    reasoning: Option<ThinkingLevel>,
    help: Option<&str>,
    context: &Context,
) -> (Vec<String>, NativeRun) {
    let _spawn = SPAWN_LOCK.lock().await;
    let folder = tempfile::tempdir().unwrap();
    let cwd = folder.path().canonicalize().unwrap();
    let cli = cwd.join("cli");
    let script = "#!/bin/sh\n[ \"$1\" = --version ] && exit\n\
                  printf '%s\\n' \"$@\" >arguments\ncat >/dev/null\nexit 1\n";
    fs::write(&cli, script).unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let log = NativeRunLog::default();
    let options = StreamOptions {
        native_cli_authorized: true,
        native_cli_cwd: Some(cwd.clone()),
        native_run: Some(log.clone()),
        reasoning,
        ..Default::default()
    };
    let model = Model::openai_compat(provider, model, "", 100, 100);
    let abilities = help.map(|help| NativeAbilities::from_help(None, help).unwrap());
    let installed = |_: &str| Ok((cli, abilities));
    let events = stream_with_executable(&model, context, &options, installed).unwrap();
    let ends = tokio::time::timeout(Duration::from_secs(60), events.collect::<Vec<_>>());
    ends.await.expect("the run ends");
    let arguments = fs::read_to_string(cwd.join("arguments")).unwrap();
    let arguments = arguments.lines().map(str::to_owned).collect();
    (arguments, *log.read().unwrap())
}

fn after<'a>(arguments: &'a [String], option: &str) -> Option<&'a str> {
    let at = arguments.iter().position(|argument| argument == option)?;
    Some(&arguments[at + 1])
}

#[tokio::test]
async fn antigravity_gets_the_effort_as_an_option_that_agrees_with_the_model_name() {
    use ThinkingLevel::{High, Low, Max, Off};
    let old = AGY_HELP.replace("  --effort ", "  --other ");
    let neon = "gemini-4-neon-high";
    for (model, level, help, name, option, saved) in [
        (
            neon,
            Some(Low),
            Some(AGY_HELP),
            Some("gemini-4-neon-low"),
            Some("low"),
            Some("low"),
        ),
        // The name has no such effort, so the option must not ask for it either.
        (
            neon,
            Some(Max),
            Some(AGY_HELP),
            Some(neon),
            Some("high"),
            Some("high"),
        ),
        (
            neon,
            Some(Low),
            Some(&*old),
            Some("gemini-4-neon-low"),
            None,
            Some("low"),
        ),
        (
            neon,
            Some(Low),
            None,
            Some("gemini-4-neon-low"),
            None,
            Some("low"),
        ),
        (
            "auto",
            Some(High),
            Some(AGY_HELP),
            None,
            Some("high"),
            Some("high"),
        ),
        (
            "auto",
            Some(Off),
            Some(AGY_HELP),
            None,
            Some("none"),
            Some("none"),
        ),
        ("auto", None, Some(AGY_HELP), None, None, None),
        ("auto", Some(High), Some(&*old), None, None, None),
        // `agy` lists a model with efforts once for each, so this one has none.
        (
            "claude-opus-5-5",
            Some(High),
            Some(AGY_HELP),
            Some("claude-opus-5-5"),
            None,
            None,
        ),
    ] {
        let context = Context::default();
        let (arguments, run) = started(("antigravity", model), level, help, &context).await;
        let case = format!("{model} {level:?} {arguments:?}");
        assert_eq!(after(&arguments, "--model"), name, "{case}");
        assert_eq!(after(&arguments, "--effort"), option, "{case}");
        assert_eq!(run.effort.as_deref(), saved, "{case}");
    }
}

#[tokio::test]
async fn the_record_counts_what_the_program_did_not_get() {
    let long = |messages, newest: &str| Context {
        messages: (0..messages)
            .map(|_| Message::user_text("x".repeat(1_000)))
            .chain([Message::user_text(newest)])
            .collect(),
        ..Default::default()
    };
    let grok = ("grok", "grok-4.7");
    for (context, says) in [
        (long(9, "go"), None),
        (long(120, "go"), Some("older messages left out")),
        (long(0, &"y".repeat(120_000)), Some("may cut them")),
    ] {
        let (_, run) = started(grok, None, None, &context).await;
        let line = run.left_out("grok");
        assert_eq!(line.is_some(), says.is_some(), "{line:?}");
        assert!(line.unwrap_or_default().contains(says.unwrap_or_default()));
        assert_eq!(run.removed_messages > 0, context.messages.len() > 100);
    }
}
