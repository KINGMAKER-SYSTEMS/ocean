use super::*;
use crate::shell::app::rewind::RewindAction;
use crate::shell::client::tests::read_http_request;
use serde_json::{json, Value};

const TURN: &str = "00000000-0000-0000-0000-000000000007";

fn plan(files: Value) -> Value {
    json!({
        "ok": true,
        "turns": [TURN],
        "folder": "/project",
        "files": files,
        "left_alone": [{"path": "target/", "reason": "Git ignores it, so Ocean has no copy"}],
        "stays": ["2 commits stay."],
        "digest": "d1",
    })
}

/// Answers one request after the other and returns them all.
async fn daemon(
    answers: Vec<(&'static str, Value)>,
) -> (DaemonClient, tokio::task::JoinHandle<Vec<(String, Value)>>) {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = DaemonClient::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, body) in answers {
            let (mut socket, _) = listener.accept().await.unwrap();
            requests.push(read_http_request(&mut socket).await);
            let body = match body {
                Value::Null => String::new(),
                body => body.to_string(),
            };
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
        requests
    });
    (client, server)
}

fn press(app: &mut App, code: KeyCode) {
    let key = crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);
    app.on_crossterm(CrosstermEvent::Key(key));
}

/// Waits for the daemon's answer and shows it.
async fn next(app: &mut App, actions: &mut mpsc::UnboundedReceiver<Action>) -> String {
    loop {
        let action = tokio::time::timeout(Duration::from_secs(20), actions.recv());
        let action = action.await.expect("an answer").unwrap();
        if matches!(action, Action::Rewind(_)) {
            app.dispatch(action);
            return render_app_to_string(app, 110, 30);
        }
    }
}

#[tokio::test]
async fn rewind_shows_the_plan_and_carries_out_exactly_that_one() {
    let changes = json!({"ok": true, "turns": [
        {
            "turn_id": "00000000-0000-0000-0000-000000000008", "started_ms": 2,
            "prompt": "write it", "files": [], "not_recorded": "Git is not installed",
        },
        {
            "turn_id": TURN, "started_ms": 1, "prompt": "fix the parser",
            "files": [{"path": "a.txt", "change": "changed"}],
        },
    ]});
    let files = json!([
        {"path": "a.txt", "action": "merge"},
        {"path": "new.txt", "action": "delete"},
    ]);
    let changed = json!({"ok": false, "error": "the project changed"});
    let (client, server) = daemon(vec![
        ("200 OK", changes),
        ("200 OK", plan(files.clone())),
        ("409 Conflict", changed),
        ("200 OK", plan(files.clone())),
        ("200 OK", plan(files)),
    ])
    .await;
    let mut app = offline_app();
    app.client = client;
    let (tx, mut actions) = mpsc::unbounded_channel();
    app.actions_tx = tx;
    let id = AgentSessionId(uuid::Uuid::from_u128(5));
    app.session_id = Some(id);

    app.dispatch(Action::Rewind(RewindAction::Open));
    let screen = next(&mut app, &mut actions).await;
    assert!(screen.contains("not recorded: Git is not installed  write it"));
    assert!(screen.contains("1 file  fix the parser"), "{screen}");

    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let screen = next(&mut app, &mut actions).await;
    for text in [
        "restore, keep later edits  a.txt",
        "delete  new.txt",
        "target/  Git ignores it, so Ocean has no copy",
        "2 commits stay.",
        "enter take back",
    ] {
        assert!(screen.contains(text), "{text}: {screen}");
    }

    // The old plan is gone when the project changed meanwhile.
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter); // only the first one counts
    let screen = next(&mut app, &mut actions).await;
    assert!(screen.contains("the project changed"), "{screen}");
    assert!(!screen.contains("new.txt"), "{screen}");
    press(&mut app, KeyCode::Enter);
    next(&mut app, &mut actions).await;
    press(&mut app, KeyCode::Enter);
    next(&mut app, &mut actions).await;
    assert!(app.rewind.is_none());
    assert!(app.status.contains("took back 2 files, 1 left alone"));

    let requests = server.await.unwrap();
    let undo = format!("POST /v1/sessions/{id}/undo HTTP/1.1");
    assert_eq!(
        requests[0].0,
        format!("GET /v1/sessions/{id}/changes HTTP/1.1")
    );
    let ask = (undo.clone(), json!({"turns": [TURN]}));
    let act = (undo, json!({"turns": [TURN], "digest": "d1"}));
    assert_eq!(requests[1..], [ask.clone(), act.clone(), ask, act]);
}

#[tokio::test]
async fn rewind_says_why_there_is_nothing_to_take_back() {
    let mut app = offline_app();
    app.dispatch(Action::Rewind(RewindAction::Open));
    assert!(app.rewind.is_none() && app.status.contains("no session yet"));

    let off = "this folder is not in a Git repository";
    let (client, _server) = daemon(vec![
        ("200 OK", json!({"ok": true, "off": off, "turns": []})),
        // A daemon that does not know the route.
        ("404 Not Found", Value::Null),
    ])
    .await;
    app.client = client;
    let (tx, mut actions) = mpsc::unbounded_channel();
    app.actions_tx = tx;
    app.session_id = Some(AgentSessionId(uuid::Uuid::from_u128(5)));
    app.dispatch(Action::Rewind(RewindAction::Open));
    let screen = next(&mut app, &mut actions).await;
    assert!(screen.contains(&format!("Ocean does not record changes here: {off}.")));
    // Keys stay in the overlay, and Enter has nothing to ask for.
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Esc);
    assert!(app.rewind.is_none());

    app.dispatch(Action::Rewind(RewindAction::Open));
    let screen = next(&mut app, &mut actions).await;
    assert!(screen.contains("does not support /rewind yet"), "{screen}");

    // An answer for a chat that is no longer open changes nothing.
    let other = AgentSessionId(uuid::Uuid::from_u128(6));
    let late = Err("late".to_string());
    app.dispatch(Action::Rewind(RewindAction::Planned(other, late)));
    assert!(!render_app_to_string(&mut app, 110, 30).contains("late"));
}
