use ocean_agent_sdk::{AgentSessionId, AgentTurnEvent, AgentTurnId, AgentTurnStatus};
use serde_json::json;
use uuid::Uuid;

use super::super::tests::{render_chat_to_string, turn_finished};
use super::*;
use crate::shell::component::Component;

const SESSION: AgentSessionId = AgentSessionId(Uuid::nil());
const TURN: AgentTurnId = AgentTurnId(Uuid::nil());

/// The daemon's answer about messages from `row` on, as it goes over the wire.
fn session(row: usize, transcript: Value, calls: Value) -> SessionDetail {
    serde_json::from_value(json!({
        "id": Uuid::nil(), "created_ms": 1, "updated_ms": 1, "model": "fake-ok",
        "provider": "fake", "turns": 400, "title": "", "state": "stored", "resumable": true,
        "transcript_start": format!("{row}-1700000000000"), "has_older": row > 0,
        "transcript": transcript, "tool_context": calls,
    }))
    .unwrap()
}

fn call(id: &str, tool: &str, arguments: Value) -> Value {
    json!({"kind": "call", "tool_call_id": id, "tool_name": tool, "arguments": arguments})
}

fn result(call: usize, tool: &str, text: &str, is_error: bool) -> Value {
    json!({
        "role": "tool", "tool_call_id": "1", "tool_name": tool, "text": text,
        "is_error": is_error, "call": call, "timestamp_ms": 5_000,
    })
}

fn opened(session: &SessionDetail) -> ChatComponent {
    let mut chat = ChatComponent::default();
    chat.load_history(Story::of_session(session));
    chat
}

fn screen(chat: &mut ChatComponent) -> String {
    render_chat_to_string(chat, 90, 60)
}

fn started(id: u128, tool: &str, arguments: &Value, at: u64) -> Action {
    Action::AgentEvent(Box::new(AgentTurnEvent::ToolCallStarted {
        session_id: SESSION,
        turn_id: TURN,
        call: ocean_agent_sdk::ToolCall {
            id: ToolCallId(Uuid::from_u128(id)),
            name: serde_json::from_value(json!(tool)).unwrap(),
            args_json: arguments.clone(),
        },
        started_at_ms: Some(at),
    }))
}

fn finished(id: u128, output: &str, ok: bool) -> Action {
    Action::AgentEvent(Box::new(AgentTurnEvent::ToolCallFinished {
        session_id: SESSION,
        turn_id: TURN,
        call_id: ToolCallId(Uuid::from_u128(id)),
        result: ocean_agent_sdk::ToolResult {
            ok,
            output: output.into(),
            metadata_json: None,
        },
    }))
}

/// Nobody typed them, also not in the messages that a page brings later.
#[test]
fn a_wake_and_the_task_of_a_helper_show_who_wrote_them() {
    let why = "Helper reader has ended: done.";
    let woken = format!("{} {why}\n\nNobody wrote this message.", wake::MARKER);
    let task = "<session_message id=\"1\" kind=\"task\" session=\"2\">\ncount the files\n\
                </session_message>\nThis is a task from another session of Ocean.";
    let rows = json!([
        {"role": "user", "text": task},
        {"role": "assistant", "text": "three"},
        {"role": "user", "text": woken},
        {"role": "assistant", "text": "They are three."},
    ]);
    let is_right = |turns: &[Turn]| {
        let expected = [
            matches!(&turns[0], Turn::Task(text) if text == "count the files"),
            matches!(&turns[1], Turn::Assistant(_)),
            matches!(&turns[2], Turn::Woken(text) if text == why),
            matches!(&turns[3], Turn::Assistant(_)),
        ];
        expected == [true; 4]
    };
    let mut chat = opened(&session(0, rows.clone(), json!([])));
    assert!(is_right(&chat.turns));
    let shown = screen(&mut chat);
    for line in [
        "task from another chat: count the files",
        "Ocean goes on: Helper reader",
    ] {
        assert!(shown.contains(line), "{shown}");
    }

    let newer = session(4, json!([{"role": "user", "text": "thanks"}]), json!([]));
    let mut chat = opened(&newer);
    let before = newer.transcript_start.unwrap();
    assert!(chat.load_older(before, Some(&session(0, rows, json!([])))));
    assert!(chat.turns.len() == 5 && is_right(&chat.turns));
}

/// Closed and opened again, a chat with an edit, a failed command, a switch of
/// login and of model and a failed turn looks as it did.
#[test]
fn a_reopened_chat_looks_like_the_live_one() {
    let edit = json!({"path": "a.rs", "old_string": "let a = 1;", "new_string": "let a = 2;"});
    let bash = json!({"command": "cargo test"});
    let mut live = ChatComponent::default();
    live.turns.push(Turn::User("fix it".into()));
    let say = |event| Action::AgentEvent(Box::new(event));
    for action in [
        say(AgentTurnEvent::AccountSwitched {
            session_id: SESSION,
            turn_id: TURN,
            provider: "anthropic".into(),
            from: "main".into(),
            to: "2".into(),
            reason: "usage limit reached".into(),
            resets_in_secs: Some(60),
        }),
        say(AgentTurnEvent::Notice {
            session_id: SESSION,
            turn_id: TURN,
            message: "3 older messages left out".into(),
        }),
        started(1, "edit", &edit, 1),
        finished(1, "edited", true),
        started(2, "bash", &bash, 2),
        finished(2, "1 test failed", false),
        say(AgentTurnEvent::ModelRerouted {
            session_id: SESSION,
            turn_id: TURN,
            requested: "one".into(),
            effective: "two".into(),
            reason: "server error".into(),
        }),
        say(AgentTurnEvent::AssistantTextDelta {
            session_id: SESSION,
            turn_id: TURN,
            delta: "One test still fails.".into(),
        }),
        turn_finished(AgentTurnStatus::Failed, Some("overloaded")),
    ] {
        live.update(&action);
    }

    use ocean_agent_sdk::notices::{account_switched, model_rerouted};
    let mut saved = session(
        0,
        json!([
            {"role": "user", "text": "fix it"},
            {"role": "notice", "text":
                account_switched("anthropic", "main", "2", "usage limit reached")},
            {"role": "notice", "text": "3 older messages left out"},
            {"role": "assistant", "text": ""},
            result(0, "edit", "edited", false),
            result(1, "bash", "1 test failed", true),
            {"role": "notice", "text": model_rerouted("one", "two", "server error")},
            {"role": "assistant", "text": "One test still fails."},
        ]),
        json!([call("1", "edit", edit), call("2", "bash", bash)]),
    );
    saved.state = SessionRunState::Errored;
    saved.last_turn_error = Some("overloaded".into());
    let mut reopened = opened(&saved);

    assert_eq!(screen(&mut reopened), screen(&mut live));
    live.toggle_tools_expanded();
    reopened.toggle_tools_expanded();
    let shown = screen(&mut reopened);
    assert_eq!(shown, screen(&mut live));
    for part in [
        "anthropic login main: usage limit reached. The turn goes on with login 2",
        "3 older messages left out",
        "let a = 2;",
        "1 test failed",
        "one: server error. The turn goes on with two",
        "turn failed",
    ] {
        assert!(shown.contains(part), "{part} in {shown}");
    }
}

#[test]
fn how_the_last_turn_ended_is_shown_only_for_the_newest_messages() {
    for (state, error, shown) in [
        (SessionRunState::Cancelled, None, Some("interrupted")),
        (SessionRunState::Errored, None, Some("no error detail")),
        (
            SessionRunState::Errored,
            Some("daemon_restarted"),
            Some("turn failed — Ocean was restarted"),
        ),
        (SessionRunState::Completed, None, None),
        (SessionRunState::Running, Some("an earlier one"), None),
    ] {
        let mut saved = session(0, json!([{"role": "user", "text": "go"}]), json!([]));
        saved.state = state;
        saved.last_turn_error = error.map(str::to_owned);
        assert_eq!(Story::page(&saved).turns.len(), 1);
        assert_eq!(
            Story::of_session(&saved).turns.len(),
            1 + usize::from(shown.is_some())
        );
        let screen = screen(&mut opened(&saved));
        assert!(screen.contains(shown.unwrap_or_default()), "{screen}");
    }
}

#[test]
fn a_call_or_a_result_that_lost_the_other_is_a_card_in_its_place() {
    let mut orphan = result(0, "grep", "found", false);
    orphan["call"] = Value::Null;
    let saved = session(
        0,
        json!([
            orphan,
            result(1, "bash", "one", false),
            {"role": "assistant", "text": "between"},
        ]),
        json!([
            call("1", "read", json!({"path": "first.rs"})),
            call("1", "bash", json!({"command": "ls"})),
            // What it drew is gone, and the daemon leaves its result out.
            call("1", "component_render", json!({"id": "a", "kind": "stat"})),
            call("1", "glob", json!({"pattern": "last"})),
        ]),
    );
    let story = Story::of_session(&saved);
    let shown: Vec<_> = story
        .turns
        .iter()
        .map(|turn| match turn {
            Turn::Tool { name, status, .. } => (name.as_str(), *status == ToolStatus::NotKept),
            Turn::Assistant(text) => (text.as_str(), false),
            _ => panic!("a card or text"),
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("grep", false),
            ("read", true),
            ("bash", false),
            ("between", false),
            ("glob", true)
        ]
    );
    assert!(screen(&mut opened(&saved)).contains("result not kept"));
}

#[test]
fn a_component_is_drawn_again_and_a_question_is_not_asked_again() {
    let draw = |id: &str, kind: &str, props: Value| {
        call(
            "1",
            "component_render",
            json!({"id": id, "kind": kind, "props": props}),
        )
    };
    let mut saved = session(
        0,
        json!([
            result(0, "component_render", "rendered", false),
            result(1, "component_render", "rendered", false),
        ]),
        json!([
            draw("a", "stat", json!({"label": "tests", "value": "12"})),
            draw("b", "confirm", json!({"title": "Deploy?"})),
        ]),
    );
    saved.components = serde_json::from_value(json!([
        draw("c", "stat", json!({"label": "old", "value": "1"})),
        draw(
            "d",
            "stat",
            json!({"label": "kept", "value": "2", "pinned": true})
        ),
    ]))
    .unwrap();
    let story = Story::of_session(&saved);
    let drawn = |turn: &Turn| match turn {
        Turn::Component { id, .. } => Some(id.clone()),
        _ => None,
    };
    assert_eq!(
        story.turns.iter().filter_map(drawn).collect::<Vec<_>>(),
        ["a"]
    );
    assert_eq!(story.pinned.as_ref().and_then(drawn).as_deref(), Some("d"));
}

/// Its rounds are saved while the chat opens, and the events that are replayed can
/// tell of a call that is already in them.
#[test]
fn a_running_chat_shows_no_call_twice() {
    let args = json!({"command": "ls"});
    let saved = session(
        0,
        json!([result(0, "bash", "one", false)]),
        json!([call("1", "bash", args.clone())]),
    );
    let mut chat = opened(&saved);
    chat.update(&started(1, "bash", &args, 4_999));
    chat.update(&finished(1, "one", true));
    assert_eq!(chat.turns.len(), 1);
    chat.update(&started(2, "bash", &args, 5_001));
    chat.update(&started(2, "bash", &args, 5_001));
    assert_eq!(chat.turns.len(), 2);
}

fn page_up(chat: &mut ChatComponent) -> Option<Action> {
    chat.handle_key(crossterm::event::KeyCode::PageUp.into())
}

#[test]
fn page_up_loads_the_earlier_messages_and_keeps_the_place() {
    let rows = |rows: std::ops::Range<usize>| {
        let rows = rows.map(|row| json!({"role": "user", "text": format!("message {row}")}));
        Value::Array(rows.collect())
    };
    let small = |chat: &mut ChatComponent| render_chat_to_string(chat, 60, 12);
    let newest = session(340, rows(340..360), json!([]));
    let mut chat = opened(&newest);
    assert!(
        !small(&mut chat).contains("earlier"),
        "the newest are in view"
    );
    let before = loop {
        match page_up(&mut chat) {
            Some(Action::LoadOlder(before)) => break before,
            Some(other) => panic!("{other:?}"),
            None => {
                small(&mut chat);
            }
        }
    };
    assert_eq!(before.row, 340);
    assert!(small(&mut chat).contains("loading 340 earlier messages"));
    assert!(page_up(&mut chat).is_none(), "asked once");

    // It did not work, so the next press asks again.
    assert!(chat.load_older(before, None));
    assert!(small(&mut chat).contains("340 earlier messages, PageUp loads them"));
    assert!(matches!(page_up(&mut chat), Some(Action::LoadOlder(_))));
    small(&mut chat);

    let page = session(1, rows(1..340), json!([]));
    assert!(chat.load_older(before, Some(&page)));
    let shown = small(&mut chat);
    assert!(shown.contains("message 339"), "{shown}");
    assert!(!chat.load_older(before, Some(&page)), "it is there");
    assert_eq!(chat.turns.len(), 359);
    chat.scroll_back = usize::MAX;
    assert!(small(&mut chat).contains("1 earlier message, PageUp loads them"));

    chat.clear_for_new_session();
    assert!(!small(&mut chat).contains("earlier"));
}

#[test]
fn a_chat_of_seventy_thousand_rows_ends_with_the_newest() {
    let rows = (0..35_000).map(|row| json!({"role": "user", "text": format!("message {row}")}));
    let mut chat = opened(&session(0, Value::Array(rows.collect()), json!([])));
    let shown = render_chat_to_string(&mut chat, 40, 12);
    assert!(shown.contains("message 34999"), "{shown}");
    // Where the offset no longer fits 16 bits, and at the first row.
    chat.scroll_back = 1_000;
    let shown = render_chat_to_string(&mut chat, 40, 12);
    let top = chat.transcript_top;
    assert!(top > usize::from(u16::MAX));
    assert!(
        shown.contains(&format!("message {}", top / 2 + 1)),
        "{shown}"
    );
    chat.scroll_back = usize::MAX;
    assert!(render_chat_to_string(&mut chat, 40, 12).contains("message 0 "));
}
