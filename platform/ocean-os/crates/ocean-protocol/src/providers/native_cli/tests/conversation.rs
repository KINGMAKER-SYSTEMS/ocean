//! When a run goes on with a conversation of its program, and what the program then gets.
//! Shell scripts stand in for the programs.
#![cfg(unix)]

use super::*;
use crate::{NativeConversation, NativeConversationSlot};
use std::{fs, os::unix::fs::PermissionsExt};

const GROK_HELP: &str =
    include_str!("../../../../../ocean-providers/tests/fixtures/grok_1.0.116_help.txt");
const AGY_HELP: &str =
    include_str!("../../../../../ocean-providers/tests/fixtures/agy_1.6.1_help.txt");

/// A program that keeps the arguments and the text of its start number `$n`, and has
/// `$asked`, the conversation that it is asked for.
const PROGRAM: &str = r#"#!/bin/sh
[ "$1" = --version ] && exit
n=$(cat starts 2>/dev/null || echo 0); n=$((n+1)); echo $n >starts
printf '%s\n' "$@" >"arguments.$n"
asked=
while [ $# -gt 0 ]; do
    case "$1" in
        --prompt-file) cat "$2" >"sent.$n" ;;
        --resume | --conversation) asked=$2 ;;
    esac
    shift
done
[ -f "sent.$n" ] || cat >"sent.$n"
"#;
const GROK_ANSWERS: &str = r#"
echo '{"type":"tool_call","toolCallId":"1","toolName":"write","rawInput":{"path":"a.rs"}}'
echo '{"type":"tool_call_update","toolCallId":"1","status":"completed"}'
printf '{"type":"text","data":"Answer %s"}\n' $n
printf '{"type":"end","stopReason":"end_turn","sessionId":"%s"}\n' "${asked:-talk-$n}"
"#;
const AGY_ANSWERS: &str = r#"
printf '{"event":"init","init":{"conversation_id":"%s"}}\n' "${asked:-talk-$n}"
printf '{"event":"result","result":{"status":"SUCCESS","response":"Answer %s"}}\n' $n
"#;

/// A chat on a program, and the conversation that is kept between its turns.
struct Chat {
    folder: tempfile::TempDir,
    model: Model,
    help: Option<String>,
    context: Context,
    kept: Option<NativeConversation>,
}

struct Turn {
    error: Option<Error>,
    /// The starts of the program: its arguments and the document that it got.
    starts: Vec<(Vec<String>, Value)>,
    run: NativeRun,
}

impl Chat {
    fn on(provider: &str, script: &str) -> Self {
        let chat = Self {
            folder: tempfile::tempdir().unwrap(),
            model: Model::openai_compat(provider, "auto", "", 100, 100),
            help: Some(
                if provider == "antigravity" {
                    AGY_HELP
                } else {
                    GROK_HELP
                }
                .into(),
            ),
            context: Context {
                system_prompt: Some("Rules".into()),
                ..Context::default()
            },
            kept: None,
        };
        chat.program(script);
        chat
    }

    fn program(&self, script: &str) {
        let cli = self.folder.path().join("cli");
        fs::write(&cli, format!("{PROGRAM}{script}")).unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn starts_so_far(&self) -> usize {
        let starts = fs::read_to_string(self.folder.path().join("starts"));
        starts.map_or(0, |starts| starts.trim().parse().unwrap())
    }

    /// Sends one more message, and puts the answer into the chat like the agent does.
    async fn say(&mut self, text: &str) -> Turn {
        self.context.messages.push(Message::user_text(text));
        self.ask(None).await
    }

    /// `stop_at`: cancel the turn when the program says this.
    async fn ask(&mut self, stop_at: Option<&str>) -> Turn {
        let _spawn = SPAWN_LOCK.lock().await;
        let before = self.starts_so_far();
        let cwd = self.folder.path().canonicalize().unwrap();
        let cli = cwd.join("cli");
        let (log, cancel) = (
            NativeRunLog::default(),
            tokio_util::sync::CancellationToken::new(),
        );
        let slot = NativeConversationSlot::new(self.kept.take());
        let options = StreamOptions {
            native_cli_authorized: true,
            native_cli_cwd: Some(cwd.clone()),
            native_run: Some(log.clone()),
            native_conversation: Some(slot.clone()),
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let help = self.help.as_deref();
        let abilities = help.map(|help| NativeAbilities::from_help(None, help).unwrap());
        let installed = |_: &str| Ok((cli, abilities));
        let events = stream_with_executable(&self.model, &self.context, &options, installed);
        let mut events = events.unwrap();
        let mut error = None;
        let mut greetings = 0;
        let reads = async {
            while let Some(event) = events.next().await {
                match event {
                    Ok(AssistantMessageEvent::Start) => greetings += 1,
                    Ok(AssistantMessageEvent::TextDelta { delta, .. })
                        if stop_at.is_some_and(|at| delta.contains(at)) =>
                    {
                        cancel.cancel()
                    }
                    Ok(AssistantMessageEvent::Done { message, .. }) => {
                        self.context.messages.push(Message::Assistant(message))
                    }
                    Ok(_) => {}
                    Err(failure) => error = Some(failure),
                }
            }
        };
        let reads = tokio::time::timeout(Duration::from_secs(60), reads).await;
        reads.expect("the run ends");
        assert_eq!(greetings, 1);
        for message in &mut self.context.messages {
            if let Message::Assistant(answer) = message {
                crate::native_run::tell_model(answer);
            }
        }
        // The next turn reads it from the saved chat.
        let saved = serde_json::to_string(&slot.take()).unwrap();
        self.kept = serde_json::from_str(&saved).unwrap();
        let starts = before + 1..=self.starts_so_far();
        let read = |name: String| fs::read_to_string(cwd.join(name)).unwrap();
        let starts = starts.map(|n| {
            let arguments = read(format!("arguments.{n}"));
            let mut sent: Value = serde_json::from_str(&read(format!("sent.{n}"))).unwrap();
            // Antigravity gets the document inside of a message.
            if let Some(document) = sent["message"]["content"].as_str() {
                sent = serde_json::from_str(document).unwrap();
            }
            (arguments.lines().map(str::to_owned).collect(), sent)
        });
        Turn {
            error,
            starts: starts.collect(),
            run: *log.read().unwrap(),
        }
    }
}

fn key() -> String {
    format!("sk-{}", "fixture0123456789abcdef")
}

impl Turn {
    /// The conversation that each start of the program was asked for.
    fn asked_for(&self) -> Vec<Option<&str>> {
        let starts = self.starts.iter();
        starts
            .map(|(arguments, _)| {
                let is_option = |it: &String| it == "--resume" || it == "--conversation";
                let at = arguments.iter().position(is_option)?;
                Some(&*arguments[at + 1])
            })
            .collect()
    }

    /// The texts of the chat in the last start.
    fn sent(&self) -> Vec<&str> {
        let (_, document) = self.starts.last().unwrap();
        let messages = document["conversation"].as_array().unwrap().iter();
        messages
            .map(|message| message["content"][0]["text"].as_str().unwrap())
            .collect()
    }

    fn system(&self) -> &str {
        self.starts.last().unwrap().1["system"].as_str().unwrap()
    }
}

#[tokio::test]
async fn a_second_message_goes_alone_into_the_same_conversation() {
    for (provider, script) in [("grok", GROK_ANSWERS), ("antigravity", AGY_ANSWERS)] {
        let mut chat = Chat::on(provider, script);
        let first = chat.say("One").await;
        assert_eq!(first.asked_for(), [None], "{provider}");
        assert_eq!((first.system(), first.sent()), ("Rules", vec!["One"]));
        for text in ["Two", "Three"] {
            let next = chat.say(text).await;
            assert!(next.error.is_none(), "{provider}: {:?}", next.error);
            assert_eq!(next.asked_for(), [Some("talk-1")], "{provider}");
            assert_eq!(next.sent(), [text], "{provider}");
            assert!(!next.system().contains("Rules"), "{provider}");
            assert_eq!(next.run.end, NativeRunEnd::Finished);
        }
    }
}

#[tokio::test]
async fn a_text_that_is_gone_from_the_chat_is_in_no_conversation_that_goes_on() {
    type Change = fn(&mut Chat);
    let changes: [(&str, Change); 7] = [
        ("an edited message", |chat| {
            chat.context.messages[0] = Message::user_text("Another");
        }),
        ("a removed message", |chat| {
            chat.context.messages.remove(0);
        }),
        // The conversation of the answer that is the last one now has more in it.
        ("the last turn taken back", |chat| {
            chat.context.messages.truncate(2);
        }),
        ("an answer that was shortened", |chat| {
            let Some(Message::Assistant(answer)) = chat.context.messages.last_mut() else {
                panic!("no answer");
            };
            answer.content = vec![Content::text("Answer")];
        }),
        ("other instructions", |chat| {
            chat.context.system_prompt = Some("Other rules".into());
        }),
        ("another model", |chat| chat.model.id = "grok-4.7".into()),
        ("another provider", |chat| {
            chat.model.provider = "antigravity".into();
            chat.help = Some(AGY_HELP.into());
            chat.program(AGY_ANSWERS);
        }),
    ];
    for (what, change) in changes {
        let mut chat = Chat::on("grok", GROK_ANSWERS);
        chat.say("One").await;
        chat.say("My password").await;
        assert!(chat.kept.is_some(), "{what}");
        change(&mut chat);
        let messages = chat.context.messages.len();
        let next = chat.say("Go on").await;
        assert_eq!(next.asked_for(), [None], "{what}");
        assert_eq!(next.sent().len(), messages + 1, "{what}");
        assert_eq!(next.sent().last(), Some(&"Go on"), "{what}");
        // From here on the new conversation goes on.
        let last = chat.say("More").await;
        assert_eq!(last.asked_for(), [Some("talk-3")], "{what}");
    }

    let mut chat = Chat::on("grok", GROK_ANSWERS);
    chat.say("One").await;
    let kept = chat.kept.take();
    let mut elsewhere = Chat::on("grok", GROK_ANSWERS);
    elsewhere.context = chat.context.clone();
    elsewhere.kept = kept;
    assert_eq!(elsewhere.say("Two").await.asked_for(), [None]);
}

#[tokio::test]
async fn a_program_that_refuses_the_conversation_gets_the_whole_chat_once() {
    let refuses = |how: &str| {
        let how = how.replace("KEY", &key());
        format!("if [ -n \"$asked\" ]; then {how}; fi\n")
    };
    for (provider, answers, how) in [
        ("grok", GROK_ANSWERS, "echo 'refused key KEY' >&2; exit 1"),
        (
            "grok",
            GROK_ANSWERS,
            r#"echo '{"type":"error","message":"no session"}'; exit 1"#,
        ),
        (
            "grok",
            GROK_ANSWERS,
            "echo 'Session is open elsewhere'; exit 1",
        ),
        ("grok", GROK_ANSWERS, "exit 0"),
        (
            "antigravity",
            AGY_ANSWERS,
            "echo 'could not find conversation' >&2; exit 1",
        ),
        // It starts another one and would work without knowing the chat.
        (
            "antigravity",
            AGY_ANSWERS,
            r#"echo '{"event":"init","init":{"conversation_id":"talk-9"}}'; sleep 300"#,
        ),
    ] {
        let mut chat = Chat::on(provider, answers);
        let first = chat.say("One").await;
        assert!(first.error.is_none());
        chat.program(&(refuses(how) + answers));
        let next = chat.say("Two").await;
        assert!(next.error.is_none(), "{how}: {:?}", next.error);
        assert_eq!(next.asked_for(), [Some("talk-1"), None], "{how}");
        assert_eq!(next.sent().len(), 3, "{how}");
        assert_eq!(next.system(), "Rules", "{how}");
        // Nothing of the refusal is in the record.
        assert_eq!(next.run.end, NativeRunEnd::Finished, "{how}");
        assert_eq!(
            (next.run.exit_code, &next.run.error_text),
            (Some(0), &None),
            "{how}"
        );
        assert!(next.run.unknown_events.is_empty(), "{how}");

        chat.program(answers);
        assert_eq!(
            chat.say("Three").await.asked_for(),
            [Some("talk-3")],
            "{how}"
        );
    }
}

#[tokio::test]
async fn a_run_that_began_or_has_a_known_reason_is_never_started_again() {
    for (provider, answers, how) in [
        (
            "grok",
            GROK_ANSWERS,
            r#"echo '{"type":"thought","data":"Hm"}'; echo 'key KEY' >&2; exit 1"#,
        ),
        (
            "grok",
            GROK_ANSWERS,
            r#"echo '{"type":"text","data":"Hm"}'; exit 1"#,
        ),
        (
            "grok",
            GROK_ANSWERS,
            r#"echo '{"type":"tool_call","toolCallId":"1","toolName":"write"}'; exit 1"#,
        ),
        (
            "grok",
            GROK_ANSWERS,
            r#"echo '{"type":"end","stopReason":"error","usage":{"input_tokens":9}}'; exit 1"#,
        ),
        (
            "grok",
            GROK_ANSWERS,
            r#"echo '{"type":"no_such_event"}'; exit 1"#,
        ),
        (
            "grok",
            GROK_ANSWERS,
            "echo 'usage balance exhausted' >&2; exit 1",
        ),
        (
            "antigravity",
            AGY_ANSWERS,
            "echo 'not logged in' >&2; exit 1",
        ),
        (
            "antigravity",
            AGY_ANSWERS,
            r#"echo '{"event":"step_update","step_update":{}}'; exit 1"#,
        ),
    ] {
        let mut chat = Chat::on(provider, answers);
        chat.say("One").await;
        chat.program(&how.replace("KEY", &key()));
        let next = chat.say("Two").await;
        assert!(next.error.is_some(), "{how}");
        assert_eq!(next.asked_for(), [Some("talk-1")], "{how}");
        assert_eq!(next.run.end, NativeRunEnd::Failed, "{how}");
        let record = serde_json::to_string(&next.run).unwrap();
        assert!(!record.contains(&key()), "{record}");
        // Nobody knows what the conversation holds now.
        assert_eq!(chat.kept, None, "{how}");
        chat.program(answers);
        assert_eq!(chat.say("Three").await.asked_for(), [None], "{how}");
    }
}

#[tokio::test]
async fn only_a_run_that_says_that_it_is_done_can_go_on() {
    let end = r#"printf '{"type":"end","stopReason":"%s","sessionId":"talk-1"}\n'"#;
    let says = r#"echo '{"type":"text","data":"Half"}'"#;
    for (script, expected) in [
        (format!("{says}; {end} max_tokens"), NativeRunEnd::CutOff),
        (format!("{says}; {end} max_turns"), NativeRunEnd::MaxTurns),
        (format!("{says}; {end} cancelled"), NativeRunEnd::Failed),
        (
            format!("{says}; {end} end_turn; exit 3"),
            NativeRunEnd::Failed,
        ),
        (
            format!("{says}; {end} end_turn; kill -9 $$"),
            NativeRunEnd::Failed,
        ),
        (says.to_owned(), NativeRunEnd::NoClosingEvent),
    ] {
        let mut chat = Chat::on("grok", &script);
        assert_eq!(chat.say("One").await.run.end, expected, "{script}");
        assert_eq!(chat.kept, None, "{script}");
    }

    // The person stops a run that goes on, also one that has just said that it is done.
    for (script, provider, answers) in [
        (format!("{says}; sleep 300"), "grok", GROK_ANSWERS),
        (format!("{says}; {end} end_turn; sleep 300"), "grok", GROK_ANSWERS),
        (
            r#"echo '{"event":"step_update","step_update":{"step_index":1,"step_type":"agent_response","state":"DONE","text_delta":"Half"}}'
               sleep 300"#.to_owned(),
            "antigravity",
            AGY_ANSWERS,
        ),
    ] {
        let mut chat = Chat::on(provider, answers);
        chat.say("One").await;
        chat.program(&script);
        chat.context.messages.push(Message::user_text("Two"));
        let stopped = chat.ask(Some("Half")).await;
        assert!(matches!(stopped.error, Some(Error::Cancelled)), "{script}");
        assert_eq!(stopped.asked_for(), [Some("talk-1")], "{script}");
        assert_eq!(stopped.run.end, NativeRunEnd::Stopped, "{script}");
        assert_eq!(chat.kept, None, "{script}");
    }
}

#[tokio::test]
async fn a_program_is_only_asked_for_what_its_help_names_and_by_a_plain_name() {
    let old = GROK_HELP.replace("--resume", "--restart");
    for help in [Some(old), None] {
        let mut chat = Chat::on("grok", GROK_ANSWERS);
        chat.say("One").await;
        chat.help = help;
        let next = chat.say("Two").await;
        assert!(next.error.is_none(), "{:?}", next.error);
        assert_eq!((next.asked_for(), next.sent().len()), (vec![None], 3));
    }

    for name in ["--yolo", "", "a b", "../a", &"a".repeat(129)] {
        let script = GROK_ANSWERS.replace("${asked:-talk-$n}", name);
        let mut chat = Chat::on("grok", &script);
        assert!(chat.say("One").await.error.is_none());
        assert_eq!(chat.kept, None, "{name}");
    }

    let cursor = r#"echo '{"type":"result","subtype":"success","result":"Yes","session_id":"a"}'"#;
    let mut chat = Chat::on("cursor", cursor);
    chat.help = None;
    assert!(chat.say("One").await.error.is_none());
    assert_eq!(chat.kept, None);
}

#[tokio::test]
async fn what_a_conversation_never_got_stays_on_the_record() {
    let mut chat = Chat::on("grok", GROK_ANSWERS);
    let long = Message::user_text("x".repeat(1_000));
    chat.context.messages = vec![long; 120];
    let first = chat.say("One").await.run.removed_messages;
    assert!(first > 0);
    let next = chat.say("Two").await;
    assert_eq!(
        (next.asked_for(), next.sent()),
        (vec![Some("talk-1")], vec!["Two"])
    );
    assert_eq!(next.run.removed_messages, first);

    // The program itself may have cut this one.
    chat.say(&"y".repeat(120_000)).await;
    assert_eq!(chat.kept, None);
}
