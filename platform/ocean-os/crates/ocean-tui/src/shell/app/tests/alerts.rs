use super::*;
use crate::shell::client::tests::prepared_daemon;
use ocean_core::{EventEnvelope, OceanEvent, PermissionStatus};
use serde_json::{json, Value};

const TURN: RequestId = uuid::Uuid::from_u128(9);

fn running() -> String {
    let turn = json!({
        "turn": TURN, "chat": null, "title": "Fix the build", "kind": "chat", "model": null,
        "folder": null, "state": "waiting_for_permission", "started_ms": 1, "tool": null,
    });
    json!({ "ok": true, "running": [turn], "needs_you": [] }).to_string()
}

/// A terminal that started [`TURN`], with an empty `ocean.toml`.
fn app(client: DaemonClient, config: &tempfile::TempDir) -> App {
    let mut app = offline_app();
    app.client = client;
    app.session_id = Some(AgentSessionId(uuid::Uuid::from_u128(7)));
    app.decision_tokens.insert(TURN, "secret".into());
    app.alerts.config_dir = config.path().into();
    app.alerts.over_ssh = false;
    app.alerts.shows_alerts = true;
    app
}

fn asked(app: &App, id: u128, args: Value) -> PermissionStatus {
    PermissionStatus {
        permission_id: uuid::Uuid::from_u128(id),
        request_id: TURN,
        session_id: app.session_id.map(|id| id.0),
        tool: "bash".into(),
        reason: "permission required for bash".into(),
        args,
        created_at: chrono::Utc::now(),
        person_required: false,
        can_always_allow: true,
        room: None,
    }
}

fn live(status: &PermissionStatus) -> Action {
    let mut event = EventEnvelope::new(OceanEvent::PermissionRequest {
        tool: status.tool.clone(),
        reason: status.reason.clone(),
        args: status.args.clone(),
        person_required: false,
        can_always_allow: true,
    });
    event.session_id = status.session_id;
    event.request_id = Some(status.request_id);
    event.permission_id = Some(status.permission_id);
    Action::OceanEvent(Box::new(event))
}

/// What the terminal gets for a question, once the daemon has named the chat.
async fn call(app: &mut App) -> Option<String> {
    let next = tokio::time::timeout(Duration::from_secs(20), app.actions_rx.recv());
    let action = next.await.expect("no call").unwrap();
    assert!(matches!(action, Action::CallSomebody { .. }), "{action:?}");
    app.dispatch(action);
    app.alerts.take()
}

#[tokio::test]
async fn a_question_calls_once_and_only_while_nobody_looks() {
    let config = tempfile::tempdir().unwrap();
    let (client, daemon) = prepared_daemon(vec![("200 OK", running()); 2]).await;
    let mut app = app(client, &config);
    let secret = json!({"command": "curl -H 'x-key: hunter2'"});
    let first = asked(&app, 1, secret.clone());
    app.dispatch(live(&first));

    app.on_input(CrosstermEvent::FocusLost);
    app.dispatch(Action::PendingPermissions(vec![first.clone()]));
    let second = asked(&app, 2, secret.clone());
    app.dispatch(live(&second));
    assert_eq!(
        call(&mut app).await.as_deref(),
        Some("\x07\x1b]9;Ocean needs you: Fix the build\x1b\\")
    );
    app.dispatch(live(&second));
    app.dispatch(Action::PendingPermissions(vec![first, second]));

    // Somebody comes back before the alert is ready.
    let third = asked(&app, 3, secret);
    app.dispatch(live(&third));
    app.on_input(CrosstermEvent::FocusGained);
    assert_eq!(call(&mut app).await, None);
    assert_eq!(daemon.await.unwrap().len(), 2, "one request for each call");
    assert!(app.actions_rx.try_recv().is_err());
}

#[tokio::test]
async fn a_terminal_without_alerts_rings_and_one_that_cannot_answer_is_quiet() {
    let config = tempfile::tempdir().unwrap();
    let (client, _daemon) = prepared_daemon(vec![("200 OK", running())]).await;
    let mut app = app(client, &config);
    app.alerts.shows_alerts = false;
    app.on_input(CrosstermEvent::FocusLost);
    let question = asked(&app, 1, json!({}));
    app.dispatch(live(&question));
    assert_eq!(call(&mut app).await.as_deref(), Some("\x07"));

    // Another screen started this turn.
    app.decision_tokens.clear();
    let question = asked(&app, 2, json!({}));
    app.dispatch(live(&question));
    // This one is answered by itself.
    app.decision_tokens.insert(TURN, "secret".into());
    app.skip_all_requests.insert(TURN);
    let question = asked(&app, 3, json!({}));
    app.dispatch(live(&question));
    let only = app.actions_rx.try_recv();
    assert!(
        matches!(&only, Ok(Action::PermissionDecided { permission_id, .. })
            if *permission_id == question.permission_id),
        "{only:?}"
    );
    tokio::task::yield_now().await;
    assert!(app.actions_rx.try_recv().is_err());
}

/// Nobody has started the turn, so nobody else would call.
#[tokio::test]
async fn a_question_calls_in_a_chat_that_ocean_woke() {
    let config = tempfile::tempdir().unwrap();
    let woken = running().replace("\"tool\":null", "\"tool\":null,\"wake\":true");
    assert!(woken.contains("wake"));
    let answers = vec![("200 OK", woken), ("200 OK", running())];
    let (client, daemon) = prepared_daemon(answers).await;
    let mut app = app(client, &config);
    app.decision_tokens.clear();
    app.on_input(CrosstermEvent::FocusLost);
    let question = asked(&app, 1, json!({}));
    app.dispatch(live(&question));
    assert!(call(&mut app).await.unwrap().contains("Ocean needs you"));

    // Another screen has started this one, and calls itself.
    let question = asked(&app, 2, json!({}));
    app.dispatch(live(&question));
    assert_eq!(daemon.await.unwrap().len(), 2);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(app.actions_rx.try_recv().is_err());
}

/// The alert of the hook appears on the computer that runs the daemon, so the
/// terminal speaks for somebody who sits at another one.
#[tokio::test]
async fn the_hook_speaks_in_place_of_the_terminal_on_the_same_computer() {
    let config = tempfile::tempdir().unwrap();
    let hook = "[[hooks.Notification]]\ncommand = \"ocean\"\nargs = [\"notify\"]\n";
    std::fs::write(config.path().join("ocean.toml"), hook).unwrap();
    for over_ssh in [false, true] {
        let (client, daemon) = prepared_daemon(vec![("200 OK", running())]).await;
        let mut app = app(client, &config);
        app.alerts.over_ssh = over_ssh;
        app.on_input(CrosstermEvent::FocusLost);
        let question = asked(&app, 1, json!({}));
        app.dispatch(live(&question));
        daemon.await.unwrap();
        if over_ssh {
            assert!(call(&mut app).await.is_some());
        } else {
            let quiet = tokio::time::timeout(Duration::from_millis(500), app.actions_rx.recv());
            assert!(quiet.await.is_err(), "two alerts for one question");
        }
    }
}

/// Chats work in different folders, and a question waits while another is open.
#[tokio::test]
async fn a_card_names_the_folder_of_the_turn_that_asks() {
    let mut app = offline_app();
    let open = |app: &mut App, chat: u128, folder: &str| {
        let id = AgentSessionId(uuid::Uuid::from_u128(chat));
        let cwd = folder.into();
        app.dispatch(Action::ResumeSession { id, cwd });
        app.opening = Opening::Done;
    };
    let send = |app: &mut App, submission_id: u64, turn: RequestId| {
        app.chat.seed_pending_submission_for_test(submission_id);
        app.dispatch(Action::SubmitPrompt {
            submission_id,
            prompt: "go".into(),
        });
        app.dispatch(Action::TurnAccepted {
            submission_id,
            turn_id: ocean_agent_sdk::AgentTurnId(turn),
        });
    };
    let shows = |app: &mut App, title: &str| {
        let screen = render_app_to_string(app, 110, 24);
        assert!(screen.contains(title), "{title}: {screen}");
        screen
    };

    open(&mut app, 1, "/w/coast");
    send(&mut app, 1, TURN);
    let waits = asked(&app, 1, json!({"command": "make"}));
    app.dispatch(live(&waits));
    shows(&mut app, "Run in /w/coast");

    open(&mut app, 2, "/w/harbor");
    let turn = uuid::Uuid::from_u128(10);
    send(&mut app, 2, turn);
    let mut other = asked(&app, 2, json!({"command": "make"}));
    other.request_id = turn;
    app.dispatch(live(&other));
    shows(&mut app, "Run in /w/harbor");

    // Another screen started the second turn that waits in the first chat.
    open(&mut app, 1, "/w/coast");
    let mut elsewhere = asked(&app, 3, json!({"command": "make"}));
    elsewhere.request_id = uuid::Uuid::from_u128(11);
    app.dispatch(Action::PendingPermissions(vec![elsewhere, waits]));
    let screen = shows(&mut app, "Run in /w/coast");
    assert!(screen.contains("Run a command"), "{screen}");
    assert!(!screen.contains("Run in /w/harbor"), "{screen}");
}
