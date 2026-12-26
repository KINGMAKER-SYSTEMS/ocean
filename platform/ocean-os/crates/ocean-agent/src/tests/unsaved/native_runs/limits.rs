//! Whose native runs have a limit of steps, what counts toward it, and what a chat shows
//! of a run that did not end by saying that it was done.

use super::*;

/// The program starts and ends `tools`, says `text` and ends in this way.
fn run_of(tools: usize, text: &str, end: NativeRunEnd) -> Events {
    let mut events = vec![Ok(AssistantMessageEvent::NativeRun)];
    for number in 0..tools {
        let id = number.to_string();
        events.push(starts(&id, "shell", json!({"command": id.clone()})));
        events.push(ends(&id, false));
    }
    let mut message = scripted_assistant(text);
    message.native_run = Some(Box::new(NativeRun {
        end,
        ..NativeRun::default()
    }));
    events.push(Ok(AssistantMessageEvent::Done {
        reason: StopReason::Stop,
        message,
    }));
    events
}

async fn sent_by(chat: &Chat, client: &str, max_turns: Option<u32>) -> PromptResponse {
    let mut request = chat.request("go");
    request.client_type = Some(client.into());
    request.max_turns = max_turns;
    chat.send(request, PromptControl::yolo(true)).await
}

fn limits(chat: &Chat) -> Vec<Option<u32>> {
    chat.script.limits.lock().unwrap().clone()
}

#[tokio::test]
async fn a_program_can_limit_the_steps_of_its_turn_and_a_chat_has_no_limit() {
    for (client, asked, expected) in [
        ("factory", Some(80), Some(80)),
        ("cli", Some(5), Some(5)),
        ("factory", None, None),
        ("tui", None, None),
        // Such as the limit that AgentsWorld puts into every chat.
        ("agentsworld-chat", Some(400), None),
    ] {
        let chat = native(vec![run_of(90, "Done.", NativeRunEnd::Finished)]);
        let response = sent_by(&chat, client, asked).await;
        assert_eq!(response.stop_reason, "completed", "{client}");
        assert_eq!(limits(&chat), [expected], "{client} {asked:?}");
        let rounds = if expected.is_some() { 91 } else { 1 };
        assert_eq!(response.model_rounds, rounds, "{client} {asked:?}");
    }
}

#[tokio::test]
async fn a_run_at_its_limit_keeps_its_steps_and_is_not_completed() {
    let chat = native(vec![
        run_of(80, "Half of it.", NativeRunEnd::MaxTurns),
        run_of(3, "All of it.", NativeRunEnd::Finished),
    ]);
    let response = sent_by(&chat, "factory", Some(80)).await;
    assert!(response.ok, "{}", response.stderr);
    assert_eq!(
        (response.stop_reason.as_str(), response.model_rounds),
        ("max_turns", 80)
    );
    let session = chat.session();
    assert_eq!(session.last_turn_status.as_deref(), Some("max_turns"));
    let text = "Half of it.\n\nI reached the step limit for this turn.";
    assert_eq!(chat.shown().last().unwrap(), &row("assistant", text));
    let run = last_answer(&chat).native_run.unwrap();
    assert_eq!((run.end, run.steps.len()), (NativeRunEnd::MaxTurns, 80));

    // The turn that follows it up has a limit of its own.
    let response = sent_by(&chat, "factory", Some(20)).await;
    assert_eq!(response.stop_reason, "completed");
    assert_eq!(chat.session().model_rounds, 84);
    assert_eq!(limits(&chat), [Some(80), Some(20)]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_hook_that_sends_the_program_back_shares_the_limit() {
    let hook = "[[hooks.Stop]]\ncommand = '/bin/sh'\n\
                args = ['-c', 'echo test it >&2; exit 2']\n";
    let replies = || {
        vec![
            run_of(6, "One.", NativeRunEnd::Finished),
            run_of(3, "Two.", NativeRunEnd::MaxTurns),
        ]
    };
    let chat = native(replies());
    chat.settings(hook);
    let response = sent_by(&chat, "factory", Some(10)).await;
    assert_eq!(limits(&chat), [Some(10), Some(3)], "{}", response.stderr);
    assert_eq!(response.stop_reason, "max_turns");
    assert_eq!(response.model_rounds, 10);

    // What is left of Ocean's own limit is none of a person's.
    let chat = native(replies());
    chat.settings(hook);
    sent_by(&chat, "tui", None).await;
    assert_eq!(limits(&chat), [None, None]);
}

/// An earlier turn of the chat has reached its own limit. The next one moves to another
/// route after a run of many steps.
#[tokio::test]
async fn the_steps_of_a_run_are_not_looked_for_in_earlier_turns() {
    let call = Content::ToolCall {
        id: "1".into(),
        name: "read".into(),
        arguments: json!({"path": "missing"}),
        thought_signature: None,
    };
    let mut chat = Chat::new(vec![
        answers(vec![call]),
        answers(vec![Content::text("Enough.")]),
    ]);
    chat.runtime.test_env = Some(provider_env(&[
        ("OCEAN_PROVIDER_FALLBACK", "deepseek/deepseek-v4-pro"),
        ("DEEPSEEK_API_KEY", "deepseek"),
    ]));
    let response = sent_by(&chat, "factory", Some(2)).await;
    assert_eq!(response.stop_reason, "max_turns", "{}", response.stderr);
    let note = "this turn's tool budget is used up";
    assert!(chat.asked().1.contains(note));

    goes_native(&chat);
    chat.script.replies.lock().unwrap().extend([
        run_of(6, "One.", NativeRunEnd::Finished),
        vec![Err(Error::Other("antigravity quota exhausted".into()))],
        answers(vec![Content::text("It goes well.")]),
    ]);
    let inbox = Arc::new(ocean_runtime::SteeringInbox::new());
    let message = ocean_runtime::SteeringMessage {
        id: "steer".into(),
        text: "How is it going?".into(),
    };
    inbox.push(message).unwrap();
    let mut request = chat.request("go");
    request.client_type = Some("factory".into());
    request.max_turns = Some(20);
    let control = PromptControl::yolo(true).with_steering(inbox);
    let response = chat.send(request, control).await;
    assert_eq!(limits(&chat)[2..], [Some(20), Some(13), Some(13)]);
    assert_eq!(response.stop_reason, "completed", "{}", response.stderr);
    assert_eq!(response.model_rounds, 8);
    let (_, words) = chat.asked();
    assert_eq!(words.matches("- shell: ").count(), 6, "{words}");
    let answer = row("assistant", "It goes well.");
    assert_eq!(chat.shown().last().unwrap(), &answer);
}

#[tokio::test]
async fn a_chat_says_how_a_run_ended_that_did_not_say_so_itself() {
    for (end, says) in [
        (
            NativeRunEnd::NoClosingEvent,
            Some("fixture 1.2 ended without saying that its work was done"),
        ),
        (
            NativeRunEnd::CutOff,
            Some("fixture 1.2 stopped in the middle of the answer, at its model's output limit"),
        ),
        (NativeRunEnd::Finished, None),
    ] {
        let chat = native(vec![run_of(0, "Fixed.", end)]);
        assert!(chat.say("go").await.ok);
        let mut shown = vec![row("user", "go"), row("assistant", "Fixed.")];
        shown.extend(says.map(|says| row(NOTICE_ROLE, says)));
        assert_eq!(chat.shown(), shown);
    }
}
