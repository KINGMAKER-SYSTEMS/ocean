use super::*;
use crate::shell::client::tests::read_http_request;
use ocean_core::SessionGoalStatus;
use serde_json::json;

fn goal(text: &str, status: SessionGoalStatus) -> SessionGoal {
    SessionGoal {
        text: text.into(),
        status,
        created_ms: 1,
        updated_ms: 2,
    }
}

#[tokio::test]
async fn session_goal_reads_and_changes_the_daemon_config() {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = DaemonClient::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let id = AgentSessionId(uuid::Uuid::from_u128(33));
    let stored = goal("ship it", SessionGoalStatus::Active);
    let answers = [
        ("200 OK", json!({ "goal": &stored })),
        ("200 OK", json!({ "goal": &stored })),
        ("200 OK", json!({ "goal": null })),
        (
            "409 Conflict",
            json!({"ok": false, "error": "session has an active operation; try again shortly"}),
        ),
        (
            "403 Forbidden",
            json!({"ok": false, "error": "a room session cannot have a goal"}),
        ),
        // An older daemon: it refuses the key, and its config has no `goal`.
        (
            "400 Bad Request",
            json!({"ok": false, "error": "invalid_request"}),
        ),
        ("200 OK", json!({ "model": "m" })),
    ];
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, body) in answers {
            let (mut socket, _) = listener.accept().await.unwrap();
            requests.push(read_http_request(&mut socket).await);
            let body = body.to_string();
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
        requests
    });

    let set = SessionGoalUpdate::Set {
        text: "ship it".into(),
    };
    assert_eq!(
        client.session_goal(id, None).await,
        Ok(Some(stored.clone()))
    );
    assert_eq!(client.session_goal(id, Some(&set)).await, Ok(Some(stored)));
    let clear = SessionGoalUpdate::Clear;
    assert_eq!(client.session_goal(id, Some(&clear)).await, Ok(None));
    for (update, expected) in [
        (Some(&set), "the session is busy"),
        (Some(&set), "a room session cannot have a goal"),
        (Some(&set), "does not support /goal"),
        (None, "does not support /goal"),
    ] {
        let error = client.session_goal(id, update).await.unwrap_err();
        assert!(error.contains(expected), "{error}");
    }

    let requests = server.await.unwrap();
    let path = format!("/v1/agent/sessions/{id}/config HTTP/1.1");
    assert_eq!(requests[0].0, format!("GET {path}"));
    assert_eq!(requests[1].0, format!("PATCH {path}"));
    assert_eq!(
        requests[1].1,
        json!({"goal": {"action": "set", "text": "ship it"}})
    );
    assert_eq!(requests[2].1, json!({"goal": {"action": "clear"}}));
}

#[tokio::test]
async fn goal_needs_a_session_and_runs_one_request_at_a_time() {
    let mut app = offline_app();
    app.dispatch(Action::Goal(None));
    assert!(app.status.contains("no session yet"), "{}", app.status);
    assert!(!app.goal_in_flight);

    let id = AgentSessionId(uuid::Uuid::from_u128(1));
    app.session_id = Some(id);
    app.dispatch(Action::Goal(Some(SessionGoalUpdate::Clear)));
    assert!(app.goal_in_flight);
    app.dispatch(Action::Goal(Some(SessionGoalUpdate::Complete)));
    assert!(app.status.contains("still in progress"), "{}", app.status);

    // An answer for a session that is no longer open stays silent.
    app.session_id = Some(AgentSessionId(uuid::Uuid::from_u128(2)));
    app.status.clear();
    let finished = |update, result| Action::GoalFinished {
        session_id: id,
        update,
        result,
    };
    app.dispatch(finished(Some(SessionGoalUpdate::Clear), Ok(None)));
    assert_eq!(app.status, "");
    assert!(!app.goal_in_flight);

    app.session_id = Some(id);
    let set = SessionGoalUpdate::Set { text: "x".into() };
    let done = goal("x", SessionGoalStatus::Done);
    for (update, result, expected) in [
        (Some(set), Err("busy".to_string()), "/goal failed · busy"),
        (
            Some(SessionGoalUpdate::Complete),
            Ok(Some(done)),
            "goal marked done",
        ),
        (Some(SessionGoalUpdate::Complete), Ok(None), "no goal set"),
        (Some(SessionGoalUpdate::Clear), Ok(None), "goal cleared"),
        (None, Ok(None), "no goal set"),
    ] {
        app.dispatch(finished(update, result));
        assert!(app.status.starts_with(expected), "{}", app.status);
    }
}
