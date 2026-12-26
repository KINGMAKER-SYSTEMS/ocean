//! What a native CLI did stays in the chat, also when its answer never came.

use super::*;
use ocean_core::SessionToolContext;
use ocean_protocol::native_run::{NativeRun, NativeRunEnd, NativeRunLog, NativeStepState};
use serde_json::json;

mod limits;

/// The record as the program's own code begins it.
pub(super) fn begun() -> NativeRun {
    NativeRun {
        version: Some("fixture 1.2".into()),
        exit_code: Some(3),
        error_text: Some("no room\nleft".into()),
        ..NativeRun::default()
    }
}

/// The answer holds the record, as the program's own code gives it.
pub(super) fn with_record(
    mut event: ocean_protocol::Result<AssistantMessageEvent>,
    log: &NativeRunLog,
) -> ocean_protocol::Result<AssistantMessageEvent> {
    if let Ok(AssistantMessageEvent::Done { message, .. }) = &mut event {
        let ended = message.native_run.take();
        log.update(|run| run.end = ended.map_or(NativeRunEnd::Finished, |run| run.end));
        message.native_run = log.read();
        message.provider = "grok".into();
    }
    event
}

fn starts(
    id: &str,
    name: &str,
    arguments: serde_json::Value,
) -> ocean_protocol::Result<AssistantMessageEvent> {
    Ok(AssistantMessageEvent::NativeToolStart {
        id: id.into(),
        name: name.into(),
        arguments,
    })
}

fn ends(id: &str, is_error: bool) -> ocean_protocol::Result<AssistantMessageEvent> {
    Ok(AssistantMessageEvent::NativeToolEnd {
        id: id.into(),
        name: "tool".into(),
        is_error,
    })
}

/// Two finished steps and an open one.
fn three_steps() -> Events {
    vec![
        Ok(AssistantMessageEvent::NativeRun),
        starts("1", "edit", json!({"path": "a.rs", "old": "x"})),
        ends("1", false),
        starts("2", "shell", json!({"command": "cargo test"})),
        ends("2", true),
        starts("3", "shell", json!({"command": "sleep 100"})),
    ]
}

fn native(replies: Vec<Events>) -> Chat {
    let chat = Chat::new(replies);
    goes_native(&chat);
    chat
}

fn goes_native(chat: &Chat) {
    let mut state = chat.runtime.state.write().unwrap();
    state.model.api = "native-cli".into();
    // Its sandbox asks once, and no person has to allow everything.
    state.model.provider = "grok".into();
}

fn last_answer(chat: &Chat) -> AssistantMessage {
    match chat.session().messages.last() {
        Some(Message::Assistant(answer)) => answer.clone(),
        other => panic!("{other:?}"),
    }
}

/// Each step in the chat with its call, as a client pairs them.
fn steps(chat: &Chat) -> Vec<(String, serde_json::Value, bool)> {
    let window = SessionWindow {
        limit: Some(50),
        ..Default::default()
    };
    let detail = chat.runtime.session_window(chat.id, window);
    let detail = detail.unwrap().expect("a chat");
    let entries = detail.transcript.iter();
    let results = entries.filter(|entry| entry.role == "tool");
    results
        .map(|entry| {
            let call: &SessionToolContext = &detail.tool_context[entry.call.unwrap()];
            assert_eq!(entry.tool_call_id.as_ref(), Some(&call.tool_call_id));
            assert_eq!(entry.tool_name.as_ref(), Some(&call.tool_name));
            let arguments = call.arguments.clone().unwrap();
            (call.tool_name.clone(), arguments, entry.is_error.unwrap())
        })
        .collect()
}

fn shown_steps() -> [(String, serde_json::Value, bool); 3] {
    let step = |tool: &str, arguments, failed| (format!("native_grok::{tool}"), arguments, failed);
    [
        step("edit", json!({"path": "a.rs"}), false),
        step("shell", json!({"command": "cargo test"}), true),
        step("shell", json!({"command": "sleep 100"}), true),
    ]
}

const LIST: &str =
    "- edit: a.rs\\n- shell: cargo test (failed)\\n- shell: sleep 100 (did not finish)";

#[tokio::test]
async fn a_failed_run_leaves_its_steps_in_the_chat() {
    let mut events = three_steps();
    events.push(Ok(AssistantMessageEvent::NativeProgress {
        usage: Usage {
            input: 12,
            output: 3,
            total_tokens: 15,
            ..Usage::default()
        },
    }));
    events.push(Err(Error::Other("native CLI failed".into())));
    let chat = native(vec![events]);
    let response = chat.say("go").await;
    assert!(!response.ok);
    assert_eq!((response.usage.input, response.usage.output), (12, 3));

    let answer = last_answer(&chat);
    assert_eq!(answer.content, [Content::text(CUT_OFF)]);
    assert_eq!((answer.usage.input, answer.usage.output), (12, 3));
    let run = answer.native_run.unwrap();
    assert_eq!((run.end, run.steps.len()), (NativeRunEnd::Failed, 3));

    assert_eq!(steps(&chat), shown_steps());
    let shown = chat.shown();
    let rows: Vec<_> = shown.iter().map(|(role, _)| role.as_str()).collect();
    assert_eq!(
        rows,
        ["user", "tool", "tool", "tool", "assistant", NOTICE_ROLE]
    );
    let why = "fixture 1.2 ended with exit code 3: no room left";
    assert_eq!(shown[5].1, why);
    let whole = chat.runtime.session_detail(chat.id).unwrap();
    assert_eq!(whole.transcript.len(), whole.messages.len());
    let kinds: Vec<_> = whole.tool_context.iter().map(|it| &*it.kind).collect();
    assert_eq!(kinds, ["call", "result"].repeat(3));

    // Another route reads what was done, and none of the rest.
    chat.runtime.state.write().unwrap().model.api = "openai-completions".into();
    assert!(chat.say("go on").await.ok);
    let (roles, words) = chat.asked();
    assert_eq!(roles, ["user", "assistant", "user"]);
    assert_eq!(words.matches(LIST).count(), 1, "{words}");
    for private in ["native_run", "no room", "fixture 1.2"] {
        assert!(!words.contains(private), "{private}: {words}");
    }
    assert!(chat.session().messages[1..]
        .iter()
        .any(|row| matches!(row, Message::Assistant(answer) if answer.native_run.is_some())));
}

/// The error of the turn only says that the program failed.
#[tokio::test]
async fn a_run_that_fails_after_a_word_and_no_step_says_why() {
    let events = vec![
        Ok(AssistantMessageEvent::NativeRun),
        shows("half"),
        Err(Error::Other("native CLI failed".into())),
    ];
    let chat = native(vec![events]);
    assert!(!chat.say("go").await.ok);
    let why = "fixture 1.2 ended with exit code 3: no room left";
    let shown = [row("user", "go"), cut("half"), row(NOTICE_ROLE, why)];
    assert_eq!(chat.shown(), shown);
    let run = last_answer(&chat).native_run.unwrap();
    assert_eq!((run.end, run.exit_code), (NativeRunEnd::Failed, Some(3)));
}

/// The program refused the turn, and another model took it over.
#[tokio::test]
async fn a_cut_off_reply_has_only_the_record_of_its_own_program() {
    let chat = native(vec![]);
    assert!(chat.say("go").await.ok);
    let mut model = chat.runtime.state.read().unwrap().model.clone();
    for (api, has_record) in [("native-cli", true), ("openai-completions", false)] {
        let unsaved = session::UnsavedTurn::default();
        unsaved.native_run().begin(begun());
        unsaved.round_starts(&model);
        model.api = api.into();
        unsaved.round_starts(&model);
        unsaved.shows("half");
        let mut session = chat.session();
        session.keep_unsaved(unsaved.take());
        let Some(Message::Assistant(answer)) = session.messages.last() else {
            panic!("no reply");
        };
        let text = format!("half\n\n{CUT_OFF}");
        assert_eq!(answer.content, [Content::text(text)]);
        assert_eq!(answer.native_run.is_some(), has_record, "{api}");
    }
}

#[tokio::test]
async fn a_stopped_run_keeps_its_steps_and_is_not_finished() {
    let mut events = three_steps();
    events.push(shows("half"));
    let chat = native(vec![events]);
    assert_eq!(chat.stop_after("half").await.stop_reason, "cancelled");
    let answer = last_answer(&chat);
    assert_eq!(
        answer.content,
        [Content::text(format!("half\n\n{CUT_OFF}"))]
    );
    let run = answer.native_run.unwrap();
    assert_eq!(run.end, NativeRunEnd::Stopped);
    assert_eq!(run.steps[2].state, NativeStepState::Unfinished);
    assert_eq!(steps(&chat), shown_steps());
    assert_ne!(chat.shown().last().unwrap().0, NOTICE_ROLE);
}

#[tokio::test]
async fn a_finished_run_is_saved_with_its_answer_only() {
    let mut events = three_steps();
    events.extend(answers(vec![Content::text("All done.")]));
    let chat = native(vec![events]);
    let response = chat.say("go").await;
    assert!(response.ok, "{}", response.stderr);
    let run = last_answer(&chat).native_run.unwrap();
    assert_eq!((run.end, run.steps.len()), (NativeRunEnd::Finished, 3));
    assert_eq!(steps(&chat), shown_steps());
    let shown = chat.shown();
    assert_eq!(
        (shown.len(), &shown[4]),
        (5, &row("assistant", "All done."))
    );
    assert!(chat.say("go on").await.ok);
    assert_eq!(chat.asked().1.matches(LIST).count(), 1);
}

#[tokio::test]
async fn a_chat_says_again_what_the_program_did_not_get() {
    let mut events = three_steps();
    events.extend(answers(vec![Content::text("All done.")]));
    let chat = native(vec![events]);
    assert!(chat.say("go").await.ok);
    let mut session = chat.session();
    let Some(Message::Assistant(answer)) = session.messages.last_mut() else {
        panic!("an answer");
    };
    answer.native_run.as_mut().unwrap().removed_messages = 3;
    session::save(&chat.runtime.config_dir, &session).unwrap();
    let shown = chat.shown();
    let line = "3 older messages left out: this chat is longer than grok reads at once";
    assert_eq!(shown[1], row(NOTICE_ROLE, line));
    assert_eq!(shown[2].0, "tool", "it was said when the run began");
}

/// The rules of a big project do not take the room of the chat, and the person hears
/// once which files the program has to read itself.
#[tokio::test]
async fn long_rules_are_named_by_their_path_and_the_person_is_told_once() {
    let chat = native(Vec::new());
    let project = chat.folder.path("project");
    let nested = format!("{project}/in");
    std::fs::create_dir_all(format!("{project}/.git")).unwrap();
    std::fs::create_dir(&nested).unwrap();
    let far = "far ".repeat(12_000);
    std::fs::write(format!("{project}/AGENTS.md"), &far).unwrap();
    std::fs::write(format!("{nested}/AGENTS.md"), "near rules").unwrap();
    let mut told = Vec::new();
    for prompt in ["go", "go on"] {
        let (sink, mut events) = mpsc::unbounded_channel();
        let control = PromptControl::yolo(true).with_event_sink(sink);
        let mut request = chat.request(prompt);
        request.cwd = nested.clone();
        assert!(chat.send(request, control).await.ok);
        while let Ok(event) = events.try_recv() {
            if let AgentEvent::Notice { message, .. } = event {
                told.push(message);
            }
        }
    }
    let line = "grok has to read AGENTS.md itself: there was no room for that in its instructions";
    assert_eq!(told, [line]);
    let shown = chat.shown();
    assert_eq!(shown[1], row(NOTICE_ROLE, line));
    assert_eq!(shown.iter().filter(|(_, text)| text == line).count(), 1);

    let seen = chat.script.seen.lock().unwrap();
    for request in seen.iter() {
        let system = request.system_prompt.as_deref().unwrap();
        assert!(system.contains("near rules") && !system.contains("far far"));
        assert!(system.contains("Read this first: /") && !system.contains("recall"));
    }
}

/// Nothing to tell: the person has the error of the turn.
#[tokio::test]
async fn a_run_without_a_step_or_a_word_leaves_no_answer() {
    let events = vec![
        Ok(AssistantMessageEvent::NativeRun),
        Err(Error::Other("native CLI failed".into())),
    ];
    let chat = native(vec![events]);
    assert!(!chat.say("go").await.ok);
    assert_eq!(chat.shown(), [row("user", "go")]);
}

/// The hook has to check every tool, and the program runs tools that Ocean does not see.
#[tokio::test]
async fn no_model_gets_a_message_that_a_hook_kept_from_the_program() {
    let chat = Chat::new(Vec::new());
    chat.settings("[[hooks.PreToolUse]]\ncommand = 'true'\non_failure = 'block'\n");
    let works = chat.runtime.snapshot();
    goes_native(&chat);
    let refused = chat.say("one").await;
    assert_eq!(refused.stop_reason, "hook_blocked");
    *chat.runtime.state.write().unwrap() = works;
    assert!(chat.say("two").await.ok);
    assert_eq!(chat.asked().0, ["user"]);
}
