use super::*;
use serde_json::json;

fn log() -> NativeRunLog {
    let log = NativeRunLog::default();
    log.begin(NativeRun::default());
    log
}

fn start(id: &str, tool: &str, arguments: Value) -> Result<AssistantMessageEvent> {
    Ok(AssistantMessageEvent::NativeToolStart {
        id: id.into(),
        name: tool.into(),
        arguments,
    })
}

fn end(id: &str, is_error: bool) -> Result<AssistantMessageEvent> {
    Ok(AssistantMessageEvent::NativeToolEnd {
        id: id.into(),
        name: "tool".into(),
        is_error,
    })
}

/// A run of finished steps.
fn run(steps: &[(&str, Value)]) -> NativeRun {
    let log = log();
    for (tool, arguments) in steps {
        log.saw(&start("id", tool, arguments.clone()));
        log.saw(&end("id", false));
    }
    *log.read().unwrap()
}

fn answer(run: NativeRun) -> AssistantMessage {
    let answer = json!({
        "content": [{"type": "text", "text": "half"}], "api": "native-cli", "provider": "grok",
        "model": "m", "stop_reason": "error", "timestamp": 1, "native_run": run
    });
    serde_json::from_value(answer).unwrap()
}

#[test]
fn a_record_keeps_the_newest_steps_and_counts_the_others() {
    let log = log();
    log.saw(&start("open", "bash", json!({"command": "sleep"})));
    for number in 0..203 {
        let id = number.to_string();
        log.saw(&start(&id, "bash", json!({"command": number.to_string()})));
        log.saw(&end(&id, number == 202));
    }
    log.saw(&start("helper", "manage_subagents", json!({})));
    // Its step is not kept any more, and nothing else gets its result.
    log.saw(&end("open", true));
    let run = log.read().unwrap();
    assert_eq!(
        (run.steps.len(), run.earlier_steps, run.helpers),
        (200, 5, 1)
    );
    assert_eq!(run.steps[0].arguments["command"], "4");
    let states: Vec<_> = run.steps[197..].iter().map(|step| step.state).collect();
    use NativeStepState::{Error, Ok, Unfinished};
    assert_eq!(states, [Ok, Error, Unfinished]);
    assert!(run.steps[198].ms.is_some());
    assert_eq!(run.steps[199].ms, None);
}

#[test]
fn a_step_says_what_it_is_about_on_one_short_line() {
    for (arguments, expected) in [
        (
            json!({"description": "d", "command": "cargo\n  test"}),
            json!({"command": "cargo test"}),
        ),
        (
            json!({"Cwd": "/w", "CommandLine": "ls"}),
            json!({"CommandLine": "ls"}),
        ),
        (
            json!({"command": ["git", "status"]}),
            json!({"command": "git status"}),
        ),
        (
            json!({"content": "text", "file_path": "a.rs"}),
            json!({"file_path": "a.rs"}),
        ),
        (
            json!({"path": "src", "pattern": "fn"}),
            json!({"pattern": "fn"}),
        ),
        (json!({"number": 1, "topic": "x"}), json!({"topic": "x"})),
        (
            json!({"command": "é".repeat(300)}),
            json!({"command": "é".repeat(200)}),
        ),
        (json!({"command": " "}), json!({})),
        (Value::Null, json!({})),
    ] {
        let run = run(&[("tool", arguments)]);
        assert_eq!(json!(run.steps[0].arguments), expected);
    }
}

#[test]
fn no_key_reaches_the_record() {
    let key = format!("sk-{}", "fixture0123456789abcdef");
    let commands = [
        format!("curl -H 'Authorization: Bearer {key}' https://example.com"),
        // The cut goes through the middle of it.
        format!("{} {key}", "x".repeat(190)),
        format!("git push https://me:{key}@example.com/a.git"),
        format!("export OTHER_TOKEN=ghx_{}", "aB3dE5fG7hJ9kL1mN3pQ"),
    ];
    for command in commands {
        let run = run(&[("bash", json!({"command": command}))]);
        let saved = serde_json::to_string(&run).unwrap();
        assert!(!saved.contains("sk-"), "{saved}");
        assert!(!saved.contains("aB3dE5"), "{saved}");
        assert!(run.told().unwrap().contains("- bash: "));
    }
    let said = error_text(&["", &format!("\u{1b}[31mrefused\n key {key}\n")]).unwrap();
    assert_eq!(said, "[31mrefused\n key [redacted]");
    assert_eq!(error_text(&["", " \n"]), None);
    let long = error_text(&[&"word ".repeat(1_000)]).unwrap();
    assert_eq!(long.chars().count(), 2_000);
}

/// A build or cache folder is often named by a hash.
#[test]
fn files_below_a_folder_with_a_random_name_keep_their_names() {
    let path = |name: &str| format!("/work/3f9a1c7e5b2d8046/src/{name}");
    let key = format!("sk-{}", "fixture0123456789abcdef");
    let run = run(&[
        ("write", json!({"path": path("one.rs")})),
        ("write", json!({"path": path("two.rs")})),
        ("write", json!({"path": path(&key)})),
    ]);
    let told = run.told().unwrap();
    for name in ["one.rs", "two.rs", "[redacted]"] {
        assert!(told.contains(&format!("- write: {}", path(name))), "{told}");
    }
    assert!(!told.contains("sk-"), "{told}");
}

/// Different commands can look the same once a part of them is hidden or cut off.
#[test]
fn commands_that_look_the_same_are_counted_in_one_line() {
    let hidden = |name: &str| format!("cd /work/3f9a1c7e5b2d8046/{name} && make");
    let long = |name: &str| format!("{} {name}", "x".repeat(200));
    let mut steps = vec![("write", json!({"path": "a.rs"}))];
    for number in 0..45 {
        steps.push((
            "shell",
            json!({"command": hidden(&format!("part{number}"))}),
        ));
    }
    for command in [&long("one"), &long("two"), "ls", "ls"] {
        steps.push(("shell", json!({"command": command})));
    }
    let told = run(&steps).told().unwrap();
    let lines: Vec<_> = told.lines().skip(1).collect();
    let cut = "x".repeat(200);
    assert_eq!(
        lines,
        [
            "- write: a.rs",
            "- shell: cd [redacted] && make (the newest of 45 that look the same)",
            &format!("- shell: {cut} (the newest of 2 that look the same)"),
            "- shell: ls]",
        ]
    );
}

#[test]
fn a_model_reads_which_files_were_changed_and_which_commands_ran() {
    let log = log();
    let steps = [
        ("read_file", json!({"target_file": "seen.rs"}), Some(false)),
        ("search_replace", json!({"file_path": "a.rs"}), Some(true)),
        ("todo_write", json!({"todos": "one"}), Some(false)),
        (
            "run_terminal_command",
            json!({"command": "cargo test"}),
            Some(true),
        ),
        ("search_replace", json!({"file_path": "a.rs"}), Some(false)),
        ("grep", json!({"pattern": "fn", "path": "src"}), Some(false)),
        (
            "writeToolCall",
            json!({"path": "b.rs", "fileText": "x"}),
            None,
        ),
    ];
    for (number, (tool, arguments, ended)) in steps.into_iter().enumerate() {
        let id = number.to_string();
        log.saw(&start(&id, tool, arguments));
        if let Some(is_error) = ended {
            log.saw(&end(&id, is_error));
        }
    }
    let mut run = *log.read().unwrap();
    run.error_text = Some("private".into());
    run.exit_code = Some(3);
    let mut messages = [Message::Assistant(answer(run))];
    tell_models(&mut messages);
    let expected = "half\n\n[Ocean's list of the files that this run changed and the commands \
                    that it ran, oldest first:\n\
                    - run_terminal_command: cargo test (failed)\n\
                    - search_replace: a.rs\n\
                    - writeToolCall: b.rs (did not finish)]";
    let sent = json!(messages);
    assert_eq!(
        sent[0]["content"],
        json!([{"type": "text", "text": expected}])
    );
    assert_eq!(sent[0].get("native_run"), None);

    let mut only_read = answer(self::run(&[("read_file", json!({"path": "a"}))]));
    tell_model(&mut only_read);
    assert_eq!(only_read.content, [Content::text("half")]);
}

#[test]
fn what_a_model_reads_of_a_long_run_is_bounded() {
    let commands = |length: usize| {
        let command =
            |number: usize| json!({"command": format!("{number} {}", "é".repeat(length))});
        let steps: Vec<_> = (0..100).map(|number| ("bash", command(number))).collect();
        run(&steps).told().unwrap()
    };
    let short = commands(3);
    assert_eq!(short.matches("- bash: ").count(), 40);
    assert!(short.contains("\n60 earlier steps are not listed.\n- bash: 60 "));
    assert!(short.ends_with("- bash: 99 ééé]"));
    let long = commands(500);
    assert!((7_000..8_300).contains(&long.len()), "{}", long.len());
    assert!(long.contains("bash: 99 "));
}

#[test]
fn commands_that_look_the_same_are_bounded_and_counted_too() {
    let shell = |command: String| ("shell", json!({"command": command}));
    let hidden = |part| shell(format!("cd /work/3f9a1c7e5b2d8046/part{part} && make"));
    let mut steps: Vec<_> = (0..45).map(hidden).collect();
    steps.extend((0..40).map(|number| shell(format!("ls {number}"))));
    let told = run(&steps).told().unwrap();
    assert!(told.contains("\n45 earlier steps are not listed.\n- shell: ls 0\n"));

    // Every line gets its note, and the notes count.
    let long = |number: usize| shell(format!("{} {}", number % 40, "x".repeat(300)));
    let told = run(&(0..80).map(long).collect::<Vec<_>>()).told().unwrap();
    assert!(
        told.contains("(the newest of 2 that look the same)"),
        "{told}"
    );
    let list = told.split_once("not listed.\n").unwrap().1;
    assert!((7_000..=8_000).contains(&list.len()), "{}", list.len());
}

#[test]
fn a_step_that_a_program_tells_of_twice_counts_once() {
    let log = log();
    for _ in 0..2 {
        log.saw(&start("id", "bash", json!({"command": "ls"})));
    }
    assert!(!log.has_used(1), "it still runs");
    log.saw(&end("id", false));
    assert!(log.has_used(1) && !log.has_used(2));
    log.update(|run| run.end = NativeRunEnd::Finished);
    assert_eq!(log.read().unwrap().steps_taken(), 2);
}

#[test]
fn a_log_forgets_only_what_was_saved() {
    let log = log();
    log.saw(&start("id", "bash", json!({"command": "ls"})));
    let first = Message::Assistant(answer(*log.read().unwrap()));
    // The next run has begun before the first one was saved.
    log.begin(NativeRun::default());
    log.forget_saved(std::slice::from_ref(&first));
    assert!(log.read().is_some());
    let second = Message::Assistant(answer(*log.read().unwrap()));
    log.forget_saved(&[first, second]);
    assert!(log.read().is_none());
}

/// As a later version could write it.
#[test]
fn a_record_that_cannot_be_read_does_not_cost_the_answer() {
    let mut saved = json!(answer(run(&[("bash", json!({"command": "ls"}))])));
    let read = |saved: &Value| serde_json::from_value::<AssistantMessage>(saved.clone()).unwrap();
    assert_eq!(read(&saved).native_run.unwrap().steps.len(), 1);
    saved["native_run"]["end"] = "a_new_ending".into();
    let answer = read(&saved);
    assert!(answer.native_run.is_none());
    assert_eq!(answer.content, [Content::text("half")]);
}

#[test]
fn people_hear_what_the_program_did_not_get() {
    let left_out = |removed_messages, shortened_messages, too_long| {
        let run = NativeRun {
            removed_messages,
            shortened_messages,
            too_long,
            ..NativeRun::default()
        };
        let read: NativeRun = serde_json::from_value(serde_json::to_value(&run).unwrap()).unwrap();
        assert_eq!(read, run);
        run.left_out("grok")
    };
    let long = "this chat is longer than grok reads at once";
    let cut = "The newest message and its instructions alone are too long for grok, which may cut \
               them";
    assert_eq!(left_out(0, 0, false), None);
    assert_eq!(
        left_out(41, 3, false).unwrap(),
        format!("41 older messages left out and 3 older tool results shortened: {long}")
    );
    assert_eq!(
        left_out(0, 1, false).unwrap(),
        format!("1 older tool result shortened: {long}")
    );
    assert_eq!(
        left_out(1, 0, true).unwrap(),
        format!("1 older message left out: {long}. {cut}")
    );
    assert_eq!(left_out(0, 0, true).unwrap(), cut);
}
