use super::*;
use crate::shell::client::tests::prepared_daemon;
use serde_json::{json, Value};

fn id(n: u128) -> AgentSessionId {
    AgentSessionId(uuid::Uuid::from_u128(n))
}

/// Take in the daemon's answer.
async fn settle(app: &mut App) {
    let action = tokio::time::timeout(Duration::from_secs(60), app.actions_rx.recv()).await;
    app.dispatch(action.expect("an answer in time").expect("an answer"));
}

#[tokio::test]
async fn each_command_asks_the_daemon_for_its_own_part() {
    let id = id(33);
    let handoff = json!({"path": "/w/h.handoff.md", "title": "Fix it", "written_ms": 5});
    let answers = [
        json!({"session": {"id": id, "messages": 3, "context": null}}),
        json!({"diff": {"root": "/w", "files": []}}),
        json!({"files": [{"path": "/w/AGENTS.md", "bytes": 3, "loaded_bytes": 3}]}),
        json!({"servers": [{"name": "gopls", "command": "gopls"}]}),
        json!({ "handoff": handoff }),
        json!({ "handoff": handoff }),
        json!({ "handoff": null }),
    ];
    let answers = answers.map(|body| ("200 OK", body.to_string()));
    let (client, server) = prepared_daemon(answers.to_vec()).await;

    assert_eq!(client.session_context(id).await, Ok(None));
    assert_eq!(client.session_diff(id).await.unwrap().root, "/w");
    assert_eq!(
        client.rules("/w").await.unwrap().files[0].path,
        "/w/AGENTS.md"
    );
    assert_eq!(client.lsp("/w").await.unwrap()[0].name, "gopls");
    let written = client.write_handoff(id, Some("then ship".into())).await;
    assert_eq!(written.unwrap().path, "/w/h.handoff.md");
    client.write_handoff(id, None).await.unwrap();
    assert_eq!(client.latest_handoff("/w").await, Ok(None));

    let requests = server.await.unwrap();
    let expected = [
        (format!("GET /v1/sessions/{id}?limit=1"), Value::Null),
        (format!("GET /v1/sessions/{id}/diff"), Value::Null),
        (
            "GET /v1/agent/rules?cwd=%2Fw&client_type=tui".into(),
            Value::Null,
        ),
        ("GET /v1/lsp?cwd=%2Fw".into(), Value::Null),
        (
            format!("POST /v1/sessions/{id}/handoff"),
            json!({"note": "then ship"}),
        ),
        (format!("POST /v1/sessions/{id}/handoff"), json!({})),
        ("GET /v1/agent/handoff?cwd=%2Fw".into(), Value::Null),
    ];
    assert_eq!(
        requests,
        expected.map(|(line, body)| (format!("{line} HTTP/1.1"), body))
    );
}

#[tokio::test]
async fn jobs_are_listed_and_stopped_one_by_one_or_all_at_once() {
    let id = id(33);
    let job = json!({
        "job": 12, "command": "make", "state": "running", "exit": null,
        "background": true, "started_ms": 5, "finished_ms": null,
    });
    let answers = [
        json!({"jobs": [job]}),
        json!({"job": {"state": "stopped"}}),
        json!({"messages": [{}, {}]}),
        json!({"messages": []}),
    ];
    let answers = answers.map(|body| ("200 OK", body.to_string()));
    let (client, server) = prepared_daemon(answers.to_vec()).await;
    assert_eq!(client.jobs(id).await.unwrap()[0].job, 12);
    let mut said = Vec::new();
    for number in [Some(12), None, None] {
        said.push(client.stop_jobs(id, number).await.unwrap());
    }
    let two = "stopped 2 commands in the background";
    assert_eq!(said, ["job 12: stopped", two, "nothing is running"]);
    let all = (
        "POST /v1/messages/cancel HTTP/1.1".to_owned(),
        json!({ "session_id": id }),
    );
    let requests = server.await.unwrap();
    assert_eq!(
        requests[0].0,
        format!("GET /v1/jobs?session_id={id} HTTP/1.1")
    );
    assert_eq!(requests[1].0, "POST /v1/jobs/12/stop HTTP/1.1");
    assert_eq!(requests[2..], [all.clone(), all]);
}

#[tokio::test]
async fn a_refused_request_says_why() {
    let too_old = "this daemon does not support /diff yet; update and restart it";
    let refusal = json!({"ok": false, "error": "session not found"}).to_string();
    let cases = [
        ("404 Not Found", refusal.as_str(), "session not found"),
        // An older daemon lacks the route or the key.
        ("404 Not Found", "", too_old),
        ("200 OK", r#"{"ok":true}"#, too_old),
        (
            "502 Bad Gateway",
            "<html>",
            "the daemon answered 502 Bad Gateway",
        ),
        ("200 OK", "<html>", "could not read the daemon's answer"),
    ];
    let answers = cases.map(|(status, body, _)| (status, body.to_string()));
    let (client, server) = prepared_daemon(answers.to_vec()).await;
    for (_, _, expected) in cases {
        assert_eq!(client.session_diff(id(1)).await.unwrap_err(), expected);
    }
    server.await.unwrap();

    let unmeasured = json!({"session": {"id": id(1), "messages": 3}}).to_string();
    let (client, server) = prepared_daemon(vec![("200 OK", unmeasured)]).await;
    let error = client.session_context(id(1)).await.unwrap_err();
    assert_eq!(error, too_old.replace("/diff", "/context"));
    server.await.unwrap();

    let nobody = DaemonClient::new("http://127.0.0.1:1").unwrap();
    let error = nobody.session_diff(id(1)).await.unwrap_err();
    assert_eq!(error, "could not reach daemon");
}

#[tokio::test]
async fn only_the_session_commands_need_a_session() {
    let mut app = offline_app();
    for (topic, needs_session) in [
        (Topic::Context, true),
        (Topic::Changes, true),
        (Topic::Extensions, false),
        (Topic::Jobs, true),
        (Topic::Spend, false),
        (Topic::Rules, false),
        (Topic::LanguageServers, false),
        (Topic::Status, false),
    ] {
        app.status.clear();
        app.dispatch(Action::Inspect(topic));
        assert_eq!(app.inspect.take().is_none(), needs_session, "{topic:?}");
        assert_eq!(app.status.contains("no session yet"), needs_session);
    }
}

#[tokio::test]
async fn the_panel_shows_the_daemons_answer_or_its_refusal() {
    let rules = json!({"files": [{"path": "/srv/AGENTS.md", "bytes": 3, "loaded_bytes": 3}]});
    let refusal = json!({"ok": false, "error": "no servers today"});
    let (client, server) = prepared_daemon(vec![
        ("200 OK", rules.to_string()),
        ("500 Internal Server Error", refusal.to_string()),
    ])
    .await;
    let mut app = offline_app();
    app.client = client;

    app.dispatch(Action::Inspect(Topic::Rules));
    let shown = render_app_to_string(&mut app, 100, 30);
    assert!(shown.contains("loading…"), "{shown}");
    settle(&mut app).await;
    let shown = render_app_to_string(&mut app, 100, 30);
    assert!(shown.contains("/srv/AGENTS.md"), "{shown}");

    app.dispatch(Action::Inspect(Topic::LanguageServers));
    settle(&mut app).await;
    let shown = render_app_to_string(&mut app, 100, 30);
    assert!(shown.contains("no servers today"), "{shown}");
    assert!(!shown.contains("loading…"), "{shown}");
    server.await.unwrap();
}

#[tokio::test]
async fn extensions_are_only_read_and_a_missing_list_says_why() {
    let listed = json!({"ok": true, "state_revision": 7, "extensions": [{
        "extension": {
            "id": "example.a", "installed": true, "digest": "sha256:ab",
            "artifact_verified": true, "manifest_valid": true, "compatible": true,
            "trusted": true, "global_enabled": false, "projects": [],
            "resources": {"services": []},
        },
        "runtime": [],
    }]});
    let busy = json!({"ok": false, "error": "extension_state_busy", "retryable": true});
    let cases = [
        ("200 OK", listed.to_string(), "trusted but off"),
        (
            "503 Service Unavailable",
            busy.to_string(),
            "Being changed, try again",
        ),
        (
            "404 Not Found",
            String::new(),
            "This daemon does not support extension listing",
        ),
    ];
    let answers = cases.clone().map(|(status, body, _)| (status, body));
    let (client, server) = prepared_daemon(answers.to_vec()).await;
    let mut app = offline_app();
    let offline = std::mem::replace(&mut app.client, client);
    for (_, _, expected) in cases {
        app.dispatch(Action::Inspect(Topic::Extensions));
        settle(&mut app).await;
        let shown = render_app_to_string(&mut app, 140, 30);
        assert!(shown.contains("EXTENSIONS"), "{shown}");
        assert!(shown.contains(expected), "{shown}");
        // Enter closes it and copies the command, where there is one.
        app.on_crossterm(key_event(KeyCode::Enter));
        assert!(app.inspect.is_none());
        let copied = matches!(
            app.actions_rx.try_recv(),
            Ok(Action::CopyToClipboard(command)) if command == "ocean extension enable example.a"
        );
        assert_eq!(copied, expected == "trusted but off");
    }
    let requests = server.await.unwrap();
    let read = ("GET /v1/extensions HTTP/1.1".to_string(), Value::Null);
    assert_eq!(requests, vec![read; 3]);
    assert_eq!(app.chat.composer_text(), "");

    app.client = offline;
    app.dispatch(Action::Inspect(Topic::Extensions));
    settle(&mut app).await;
    let shown = render_app_to_string(&mut app, 140, 30);
    assert!(shown.contains("could not reach daemon"), "{shown}");
}

#[tokio::test]
async fn mcp_shows_what_the_command_says_and_its_end_as_a_notice() {
    let servers = json!({"settings_problems": [], "servers": [
        {"name": "notes", "state": "needs_sign_in", "tools": []},
    ]});
    let (client, server) = prepared_daemon(vec![("200 OK", servers.to_string())]).await;
    let mut app = offline_app();
    app.client = client;
    app.dispatch(Action::Mcp(String::new()));
    settle(&mut app).await;
    let shown = render_app_to_string(&mut app, 100, 30);
    assert!(shown.contains("TOOL SERVERS"), "{shown}");
    assert!(
        shown.contains("needs a sign-in: `/mcp login notes`"),
        "{shown}"
    );
    let requests = server.await.unwrap();
    assert_eq!(requests[0].0, "GET /v1/mcp/servers HTTP/1.1");

    app.dispatch(Action::Mcp("add 'notes".into()));
    // Closed before it ends.
    app.on_crossterm(key_event(KeyCode::Esc));
    settle(&mut app).await;
    settle(&mut app).await;
    assert_eq!(app.status, "missing closing quote");
    assert!(app.inspect.is_none());

    app.dispatch(Action::Mcp("forget notes".into()));
    settle(&mut app).await;
    let shown = render_app_to_string(&mut app, 100, 30);
    assert!(shown.contains("Usage: /mcp"), "{shown}");
}

#[tokio::test]
async fn the_open_panel_owns_the_input() {
    let mut app = offline_app();
    app.dispatch(Action::Inspect(Topic::Rules));
    app.on_crossterm(key_event(KeyCode::Char('x')));
    app.on_crossterm(CrosstermEvent::Paste("pasted".into()));
    assert_eq!(app.chat.composer_text(), "");
    assert!(app.inspect.is_some());

    app.on_crossterm(key_event(KeyCode::Esc));
    assert!(app.inspect.is_none());
    // An answer that comes later does not open it again.
    settle(&mut app).await;
    assert!(app.inspect.is_none());
}

fn handover() -> HandoffFile {
    HandoffFile {
        path: "/w/h.handoff.md".into(),
        title: "Fix the retry".into(),
        git_branch: Some("topic".into()),
        written_ms: chrono::Utc::now().timestamp_millis(),
        outdated: Vec::new(),
    }
}

fn finished(
    session_id: Option<AgentSessionId>,
    note: &str,
    result: Result<Option<HandoffFile>, String>,
) -> Action {
    Action::HandoffFinished {
        session_id,
        note: note.into(),
        result,
    }
}

#[tokio::test]
async fn a_chat_writes_its_handover_once_and_says_where() {
    let mut app = offline_app();
    app.session_id = Some(id(1));
    app.dispatch(Action::Handoff("then ship".into()));
    app.dispatch(Action::Handoff("then ship".into()));
    assert!(app.status.contains("still in progress"), "{}", app.status);
    settle(&mut app).await;
    assert_eq!(app.status, "/handoff failed · could not reach daemon");
    assert!(!app.handoff_in_flight);

    app.dispatch(finished(app.session_id, "", Ok(Some(handover()))));
    let shown = render_app_to_string(&mut app, 100, 30);
    assert!(shown.contains("handover written"), "{shown}");
    assert!(shown.contains("/w/h.handoff.md"), "{shown}");

    // The user has opened a new chat in the meantime, and still learns of it.
    app.session_id = None;
    app.dispatch(finished(Some(id(1)), "", Ok(Some(handover()))));
    assert!(app.status.starts_with("handover written"), "{}", app.status);
    assert_eq!(app.chat.composer_text(), "");
}

#[tokio::test]
async fn a_new_chat_continues_from_the_newest_handover() {
    let mut app = offline_app();
    let mut stale = handover();
    // The session that wrote it had itself continued from another.
    stale.title = "Continue: Fix the retry".into();
    stale.outdated = vec!["a.rs has fn b".into(), "c.rs exists".into()];
    app.dispatch(finished(None, "then ship", Ok(Some(stale))));
    assert_eq!(
        app.chat.composer_text(),
        "Continue: Fix the retry\n\nThe handover is in `/w/h.handoff.md`. The files no longer \
         bear out these statements in it:\n- a.rs has fn b\n- c.rs exists\n\nthen ship"
    );
    assert_eq!(app.status, "handover written just now on topic");

    let mut app = offline_app();
    app.dispatch(finished(None, "", Ok(None)));
    assert!(app.status.starts_with("no handover in this folder yet"));
    // The first message went out before the answer came.
    app.session_id = Some(id(2));
    app.dispatch(finished(None, "", Ok(Some(handover()))));
    assert_eq!(app.chat.composer_text(), "");
}

/// The sums are on the screen before the limits, which can take seconds.
#[tokio::test]
async fn spend_shows_what_was_used_and_then_what_is_left() {
    let sums = |requests: u64, nano_usd: i64| {
        json!({
            "requests": requests, "failed": 0, "unknown_tokens": 0, "unknown_cost": 0,
            "tokens": {"fresh": 1, "cached": 0, "written": 0, "output": 0, "reasoning": 0},
            "nano_usd": nano_usd, "total_ms": 1,
        })
    };
    // One of the questions is by client.
    let mut helpers = sums(3, 450_000_000);
    helpers["client"] = json!(ocean_core::clients::HELPER);
    let report = |total: Value| {
        let usage = json!({
            "by": "client", "since_ms": 0, "total": total, "groups": [helpers], "left_out": 0,
        });
        ("200 OK", json!({"ok": true, "usage": usage}).to_string())
    };
    let limits = json!({"ok": true, "limits": [
        {"provider": "claude-code", "login": "main", "windows": [
            {"name": "5h", "used_percent": 42.0, "resets_at_ms": null, "seconds": 18000,
             "read_at_ms": 0},
        ]},
    ]});
    let (client, server) = prepared_daemon(vec![
        report(sums(12, 1_230_000_000)),
        report(sums(12, 1_230_000_000)),
        report(sums(12, 1_230_000_000)),
        report(sums(12, 1_230_000_000)),
        ("200 OK", limits.to_string()),
    ])
    .await;
    let mut app = offline_app();
    app.client = client;
    app.session_id = Some(id(7));
    app.dispatch(Action::Inspect(Topic::Spend));
    settle(&mut app).await;
    let shown = render_app_to_string(&mut app, 100, 40);
    for text in [
        "This chat ",
        "Today ",
        "Seven days ",
        "$1.23",
        "· helpers      $0.45",
        "asking…",
    ] {
        assert!(shown.contains(text), "{text}\n{shown}");
    }
    settle(&mut app).await;
    let shown = render_app_to_string(&mut app, 100, 40);
    assert!(shown.contains("42% used  5h"), "{shown}");
    assert!(!shown.contains("asking…"), "{shown}");

    let mut requests: Vec<String> = server.await.unwrap().into_iter().map(|it| it.0).collect();
    assert_eq!(requests.pop().unwrap(), "GET /v1/limits HTTP/1.1");
    // The questions about sums arrive in any order.
    requests.sort();
    let by_client = requests.remove(0);
    assert!(
        by_client.starts_with("GET /v1/usage?by=client&since="),
        "{by_client}"
    );
    let of_chat = format!("GET /v1/usage?by=login&since=0&session={} HTTP/1.1", id(7));
    assert_eq!(requests.remove(0), of_chat);
    let since = |line: &str| -> i64 {
        let line = line.strip_prefix("GET /v1/usage?by=login&since=").unwrap();
        line.strip_suffix(" HTTP/1.1").unwrap().parse().unwrap()
    };
    let (week, today) = (since(&requests[0]), since(&requests[1]));
    let now = chrono::Utc::now().timestamp_millis();
    let day = 24 * 60 * 60 * 1_000;
    assert!(
        (now - 7 * day - 120_000..=now - 7 * day).contains(&week),
        "{week}"
    );
    // A day is an hour longer when the clocks go back.
    assert!(
        (now - day - 60 * 60 * 1_000..=now).contains(&today),
        "{today}"
    );
}

#[tokio::test]
async fn spend_says_that_the_daemon_is_too_old() {
    let (client, server) = prepared_daemon(vec![("404 Not Found", String::new()); 3]).await;
    let mut app = offline_app();
    app.client = client;
    app.dispatch(Action::Inspect(Topic::Spend));
    settle(&mut app).await;
    let shown = render_app_to_string(&mut app, 100, 30);
    let too_old = "this daemon does not support /spend yet";
    assert!(shown.contains(too_old), "{shown}");
    server.abort();
}

/// `y` sends what the panel shows, with the owner's key, and shows the rules
/// again. Any other time it does nothing.
#[cfg(unix)]
#[tokio::test]
async fn the_rules_panel_trusts_the_project_it_shows() {
    let skills = json!({"root": "/w", "count": 6, "sources": ["claude"]});
    let answers = [
        json!({"files": [], "untrusted_skills": skills}),
        json!({"ok": true}),
        json!({"files": []}),
    ];
    let answers = answers.map(|body| ("200 OK", body.to_string()));
    let (mut client, server) = prepared_daemon(answers.to_vec()).await;
    let key = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(key.path(), "test-operator-key").unwrap();
    client.owner_key = key.path().to_owned();
    let mut app = offline_app();
    app.client = client;
    app.workspace_root = "/w".into();

    app.dispatch(Action::Inspect(Topic::Rules));
    app.on_crossterm(key_event(KeyCode::Char('y')));
    settle(&mut app).await;
    let shown = render_app_to_string(&mut app, 100, 30);
    assert!(
        shown.contains("Trust this project's 6 skills? y"),
        "{shown}"
    );
    app.on_crossterm(key_event(KeyCode::Char('y')));
    settle(&mut app).await;
    let shown = render_app_to_string(&mut app, 100, 30);
    assert!(shown.contains("No instruction files"), "{shown}");
    assert!(!shown.contains("Trust this"), "{shown}");
    app.on_crossterm(key_event(KeyCode::Char('y')));
    assert!(app.inspect.is_some());

    let requests = server.await.unwrap();
    let rules = "GET /v1/agent/rules?cwd=%2Fw&client_type=tui HTTP/1.1".to_string();
    let trust = json!({"root": "/w", "sources": ["claude"]});
    assert_eq!(
        requests,
        [
            (rules.clone(), Value::Null),
            ("POST /v1/agent/rules/trust HTTP/1.1".into(), trust),
            (rules, Value::Null),
        ]
    );
}
