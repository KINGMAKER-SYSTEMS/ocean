use super::*;
use crate::shell::{
    app::provider_wait::WaitAction, client::tests::prepared_daemon, running::RunningList,
};
use ocean_agent_sdk::{AgentTurnEvent, AgentTurnStatus};
use serde_json::{json, Value};

const CHAT: uuid::Uuid = uuid::Uuid::from_u128(7);
const TURN: uuid::Uuid = uuid::Uuid::from_u128(9);

fn wait() -> Value {
    let until_ms = chrono::Utc::now().timestamp_millis() + 3_600_000;
    json!({
        "message": TURN, "turn": TURN, "provider": "Claude", "model": "claude-opus-5-5",
        "until_ms": until_ms,
    })
}

fn told(waiting: Value) -> Action {
    Action::AgentEvent(Box::new(AgentTurnEvent::Extension {
        extension: "ocean.turn_waiting".into(),
        payload: json!({ "session_id": CHAT, "waiting": waiting }),
        scope: Some(AgentSessionId(CHAT)),
    }))
}

fn finished() -> Action {
    let event = json!({
        "type": "turn_finished", "session_id": CHAT, "turn_id": TURN,
        "status": AgentTurnStatus::Failed, "error": "usage limit reached",
    });
    Action::AgentEvent(Box::new(serde_json::from_value(event).unwrap()))
}

fn listed(chat: uuid::Uuid, waiting: Value) -> Action {
    let turn = json!({
        "turn": TURN, "chat": chat, "title": "Fix the build", "model": "claude-opus-5-5",
        "folder": "/w/coast", "state": "waiting", "started_ms": null, "tool": null,
        "waiting": waiting,
    });
    let list: RunningList =
        serde_json::from_value(json!({ "running": [turn], "needs_you": [] })).unwrap();
    Action::FlowRunning(Ok(list))
}

fn app_in_chat() -> App {
    let mut app = offline_app();
    app.session_id = Some(AgentSessionId(CHAT));
    app
}

#[tokio::test]
async fn a_chat_says_until_when_it_waits_and_what_can_be_done() {
    let mut app = app_in_chat();
    app.dispatch(told(wait()));
    app.dispatch(finished());
    let screen = render_app_to_string(&mut app, 110, 24);
    assert!(screen.contains("waiting for Claude until "), "{screen}");
    assert!(screen.contains("Esc cancels"), "{screen}");
    assert!(screen.contains("Claude cannot answer now."), "{screen}");
    assert!(!screen.contains("turn failed"), "{screen}");

    // It went on, or somebody cancelled it on another screen.
    app.dispatch(told(Value::Null));
    let screen = render_app_to_string(&mut app, 110, 24);
    assert!(!screen.contains("waiting for Claude"), "{screen}");
}

#[tokio::test]
async fn the_daemons_list_tells_a_terminal_that_was_not_there_and_only_about_its_chat() {
    let mut app = app_in_chat();
    app.dispatch(listed(CHAT, wait()));
    let screen = render_app_to_string(&mut app, 110, 24);
    assert!(screen.contains("waiting for Claude until "), "{screen}");
    assert!(screen.contains("waits for Claude"), "{screen}");
    app.dispatch(listed(uuid::Uuid::from_u128(8), wait()));
    let screen = render_app_to_string(&mut app, 110, 24);
    assert!(!screen.contains("waiting for Claude until "), "{screen}");
}

/// The saved chat says only that its last turn failed.
#[tokio::test]
async fn a_chat_that_is_opened_again_says_that_it_waits_and_not_that_it_failed() {
    let session = json!({
        "id": CHAT, "created_ms": 1, "updated_ms": 1, "model": "claude-opus-5-5",
        "provider": "claude-code", "turns": 1, "title": "", "resumable": true,
        "state": "errored", "last_turn_error": "provider returned an error (status 429)",
        "transcript": [{ "role": "user", "text": "Fix the build" }],
    });
    let session: ocean_core::SessionDetail = serde_json::from_value(session).unwrap();
    let says = |app: &mut App| {
        let screen = render_app_to_string(app, 110, 24);
        let waits = screen.contains("Claude cannot answer now.");
        assert_ne!(waits, screen.contains("turn failed"), "{screen}");
        waits
    };
    let story = || crate::shell::components::chat::Story::of_session(&session);
    let mut app = app_in_chat();
    app.chat.load_history(story());
    assert!(!says(&mut app));
    app.dispatch(listed(CHAT, wait()));
    assert!(says(&mut app));
    // The connection came back, and the chat was read once more.
    app.chat.load_synchronized_history(story());
    assert!(says(&mut app));

    // Below the end of the turn stands what was to follow it.
    let mut app = app_in_chat();
    app.dispatch(Action::AgentEvent(Box::new(
        serde_json::from_value(json!({
            "type": "turn_started", "session_id": CHAT, "turn_id": TURN,
        }))
        .unwrap(),
    )));
    for letter in "next".chars() {
        app.on_crossterm(key_event(KeyCode::Char(letter)));
    }
    app.on_crossterm(CrosstermEvent::Key(crossterm::event::KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::ALT,
    )));
    app.chat.load_synchronized_history(story());
    assert!(!says(&mut app));
    app.dispatch(listed(CHAT, wait()));
    assert!(says(&mut app));
    let screen = render_app_to_string(&mut app, 110, 24);
    assert!(screen.contains("next"), "{screen}");
}

#[tokio::test]
async fn esc_cancels_and_now_and_another_model_start_it() {
    let done = json!({ "ok": true, "message": "cancelled" }).to_string();
    let gone = json!({ "ok": false, "error": "not_waiting" }).to_string();
    let answers = [
        ("200 OK", done.clone()),
        ("200 OK", done.clone()),
        ("202 Accepted", done.clone()),
        ("404 Not Found", gone),
    ];
    let (client, server) = prepared_daemon(answers.to_vec()).await;
    let mut app = app_in_chat();
    app.client = client;
    app.dispatch(told(wait()));
    let answered = async |app: &mut App| {
        let answer = async {
            loop {
                let action = app.actions_rx.recv().await.unwrap();
                if matches!(action, Action::ProviderWait(_)) {
                    app.dispatch(action);
                    break;
                }
            }
        };
        let wait = std::time::Duration::from_secs(10);
        tokio::time::timeout(wait, answer).await.unwrap();
        app.status.clone()
    };
    let stays = "cancelled · the finished work stays in the chat";
    app.on_crossterm(key_event(KeyCode::Esc));
    assert_eq!(answered(&mut app).await, stays);
    let helper = json!({ "id": TURN, "chat": CHAT, "title": "reader: count", "doing": "thinks" });
    let list = json!({ "running": [], "needs_you": [], "helpers": [helper] });
    app.flow
        .set_running(Ok(serde_json::from_value(list).unwrap()));
    app.dispatch(Action::ProviderWait(WaitAction::Cancel));
    let go_on = "cancelled · its helpers go on, and /stop stops them";
    assert_eq!(answered(&mut app).await, go_on);
    app.dispatch(Action::ProviderWait(WaitAction::Start(None)));
    assert_eq!(answered(&mut app).await, "goes on now");
    let other = WaitAction::Start(Some("xai/grok-4.7".into()));
    app.dispatch(Action::ProviderWait(other));
    let notice = answered(&mut app).await;
    assert!(notice.contains("this chat no longer waits"), "{notice}");

    let requests = server.await.unwrap();
    let cancel = format!("POST /v1/requests/{TURN}/cancel HTTP/1.1");
    assert_eq!([&requests[0].0, &requests[1].0], [&cancel; 2]);
    let start = format!("POST /v1/requests/{TURN}/start HTTP/1.1");
    let started = |model| (start.clone(), json!({ "model_id": model }));
    assert_eq!(requests[2], started(Value::Null));
    assert_eq!(requests[3], started(json!("xai/grok-4.7")));
}

#[tokio::test]
async fn a_queued_message_follows_the_turn_that_waits() {
    let mut app = app_in_chat();
    let started = json!({ "type": "turn_started", "session_id": CHAT, "turn_id": TURN });
    app.dispatch(Action::AgentEvent(Box::new(
        serde_json::from_value(started).unwrap(),
    )));
    for letter in "next".chars() {
        app.on_crossterm(key_event(KeyCode::Char(letter)));
    }
    app.on_crossterm(CrosstermEvent::Key(crossterm::event::KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::ALT,
    )));
    app.dispatch(told(wait()));
    app.dispatch(finished());
    assert!(!app.chat.is_busy());
    assert_eq!(app.chat.paused_queued_prompt_count(), 0);
    // Once nothing goes on any more, the person decides about it.
    app.dispatch(told(Value::Null));
    assert_eq!(app.chat.paused_queued_prompt_count(), 1);
}
