use super::*;

async fn write_json_reply(
    socket: &mut tokio::net::TcpStream,
    status: &str,
    json: serde_json::Value,
) {
    use tokio::io::AsyncWriteExt;
    let body = json.to_string();
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(resp.as_bytes()).await.unwrap();
}

#[tokio::test]
async fn set_session_title_patches_config_with_title_body() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let sid = AgentSessionId(uuid::Uuid::from_u128(33));
    let wrong = AgentSessionId(uuid::Uuid::from_u128(34));
    let server = tokio::spawn(async move {
        let ok = |id, title| {
            (
                "200 OK",
                serde_json::json!({"session_id": id, "title": title, "title_source": "user"}),
            )
        };
        let busy = (
            "409 Conflict",
            serde_json::json!({"ok": false, "error": "session has an active operation; try again shortly"}),
        );
        let mut reqs = Vec::new();
        for (status, json) in [
            ok(sid, "Persisted normalized"),
            ok(wrong, "Wrong"),
            busy,
            ok(sid, "After busy"),
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            reqs.push(crate::shell::client::tests::read_http_request(&mut socket).await);
            write_json_reply(&mut socket, status, json).await;
        }
        reqs
    });

    let client = crate::shell::client::DaemonClient::new(&format!("http://{address}")).unwrap();
    let saved = client
        .set_session_title(sid, "  Raw   title  ")
        .await
        .unwrap();
    assert_eq!(
        (saved.session_id, saved.title.as_str()),
        (sid, "Persisted normalized")
    );
    assert!(client
        .set_session_title(sid, "Expected")
        .await
        .unwrap_err()
        .contains("mismatched session id"));
    let mut waits = 0usize;
    let retried = client
        .set_session_title_when_idle(sid, "After busy", || waits += 1)
        .await
        .unwrap();
    assert_eq!((retried.title.as_str(), waits), ("After busy", 1));

    let reqs = server.await.unwrap();
    let line = format!("PATCH /v1/agent/sessions/{sid}/config HTTP/1.1");
    assert_eq!(reqs[0].0, line);
    assert_eq!(reqs[0].1, serde_json::json!({"title": "  Raw   title  "}));
    assert_eq!(reqs[2].1, serde_json::json!({"title": "After busy"}));
    assert_eq!(reqs[3].1, serde_json::json!({"title": "After busy"}));
}

#[tokio::test]
async fn set_session_title_serializes_waits_and_fences_stale_completions() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let session = resumable_session(8, "initial");
    let sid = AgentSessionId(uuid::Uuid::parse_str(&session.id).unwrap());
    let (first_tx, first_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let mut seen = Vec::new();
        let (mut first_tx, mut release_rx) = (Some(first_tx), Some(release_rx));
        let ok = |t| {
            (
                "200 OK",
                serde_json::json!({"session_id": sid, "title": t, "title_source": "user"}),
            )
        };
        let busy = (
            "409 Conflict",
            serde_json::json!({"ok": false, "error": "session has an active operation; try again shortly"}),
        );
        for (step, (status, json)) in [busy, ok("First title"), ok("Persisted normalized")]
            .into_iter()
            .enumerate()
        {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (_, body) = crate::shell::client::tests::read_http_request(&mut socket).await;
            seen.push(body["title"].as_str().unwrap().to_string());
            if step == 0 {
                let _ = first_tx.take().unwrap().send(());
                let _ = release_rx.take().unwrap().await;
            }
            write_json_reply(&mut socket, status, json).await;
        }
        seen
    });
    let mut app = launch_app();
    app.client = crate::shell::client::DaemonClient::new(&format!("http://{address}")).unwrap();
    app.session_id = Some(sid);
    app.resume_sessions = vec![session];
    app.dispatch(Action::SetSessionTitle("First title".into()));
    first_rx.await.unwrap();
    app.session_id = Some(AgentSessionId(uuid::Uuid::from_u128(99)));
    app.session_id = Some(sid);
    app.dispatch(Action::SetSessionTitle("  Second   title  ".into()));
    assert_eq!(app.status, "rename queued · waiting for prior rename");
    let _ = release_tx.send(());
    let deadline = Instant::now() + Duration::from_secs(3);
    while app.resume_sessions[0].title != "Persisted normalized" {
        assert!(Instant::now() < deadline, "status: {}", app.status);
        if let Ok(Some(action)) =
            tokio::time::timeout(Duration::from_millis(50), app.actions_rx.recv()).await
        {
            app.dispatch(action);
            assert_ne!(app.resume_sessions[0].title, "First title");
        }
    }
    assert_eq!(app.status, "session renamed · Persisted normalized");
    assert!(!app.session_title_saves.contains_key(&sid));
    assert_eq!(
        server.await.unwrap(),
        vec!["First title", "First title", "  Second   title  "]
    );
}

#[tokio::test]
async fn queued_rename_failure_retains_earlier_confirmed_title() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let session = resumable_session(11, "initial");
    let sid = AgentSessionId(uuid::Uuid::parse_str(&session.id).unwrap());
    let (first_tx, first_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (mut first_tx, mut release_rx) = (Some(first_tx), Some(release_rx));
        let replies = [
            (
                "200 OK",
                serde_json::json!({"session_id": sid, "title": "First confirmed", "title_source": "user"}),
            ),
            (
                "500 Internal Server Error",
                serde_json::json!({"ok": false, "error": "internal server error"}),
            ),
        ];
        for (step, (status, json)) in replies.into_iter().enumerate() {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = crate::shell::client::tests::read_http_request(&mut socket).await;
            if step == 0 {
                let _ = first_tx.take().unwrap().send(());
                let _ = release_rx.take().unwrap().await;
            }
            write_json_reply(&mut socket, status, json).await;
        }
    });

    let mut app = launch_app();
    app.client = crate::shell::client::DaemonClient::new(&format!("http://{address}")).unwrap();
    app.session_id = Some(sid);
    app.resume_sessions = vec![session.clone()];
    app.rail.replace_sessions(vec![session]);

    app.dispatch(Action::SetSessionTitle("First confirmed".into()));
    first_rx.await.unwrap();
    app.dispatch(Action::SetSessionTitle("Second fails".into()));
    let _ = release_tx.send(());

    let deadline = Instant::now() + Duration::from_secs(3);
    while app.session_title_saves.contains_key(&sid) {
        assert!(Instant::now() < deadline, "status: {}", app.status);
        if let Ok(Some(action)) =
            tokio::time::timeout(Duration::from_millis(50), app.actions_rx.recv()).await
        {
            app.dispatch(action);
        }
    }
    server.await.unwrap();
    assert_eq!(app.resume_sessions[0].title, "First confirmed");
    assert!(app.status.starts_with("could not rename session"));
    // Verify rail cached the confirmed fallback title too (without rediscovery).
    app.show_sessions = true;
    let screen = render_app_to_string(&mut app, 120, 24);
    assert!(screen.contains("First confirmed"), "{screen}");
}

#[tokio::test]
async fn stale_resume_discovery_reconciles_confirmed_rename_without_overwriting_fresh_disk() {
    let mut app = launch_app();
    app.launch_open = false;
    app.resume_open = true;
    app.resume_loading = true;
    let session = resumable_session(12, "Old title");
    let sid = AgentSessionId(uuid::Uuid::parse_str(&session.id).unwrap());

    // Simulate a rename confirmed while a resume scan (title_epoch 0) is in flight.
    app.session_id = Some(sid);
    app.session_title_saves.insert(
        sid,
        SessionTitleSaveState {
            latest_generation: 1,
            in_flight_generation: Some(1),
            queued: None,
            last_confirmed: None,
        },
    );
    app.dispatch(Action::SessionTitleResolved {
        session_id: sid,
        generation: 1,
        result: Ok(crate::shell::client::SessionTitleResponse {
            session_id: sid,
            title: "Confirmed title".into(),
        }),
    });
    assert_eq!(app.session_title_epoch, 1);

    // Late scan captured before the rename must NOT revert to "Old title".
    app.dispatch(Action::ResumeSessionsLoaded {
        workspace_root: app.workspace_root.clone(),
        include_all: false,
        title_epoch: 0,
        fell_back_global: false,
        hidden: Default::default(),
        sessions: vec![session.clone()],
    });
    assert!(!app.resume_loading);
    assert_eq!(app.resume_sessions[0].title, "Confirmed title");

    // A newer scan started AFTER the rename (title_epoch 1) honors external disk updates.
    let mut external = session;
    external.title = "External rename".into();
    app.dispatch(Action::ResumeSessionsLoaded {
        workspace_root: app.workspace_root.clone(),
        include_all: false,
        title_epoch: 1,
        fell_back_global: false,
        hidden: Default::default(),
        sessions: vec![external],
    });
    assert_eq!(app.resume_sessions[0].title, "External rename");
}

#[tokio::test]
async fn rename_rail_miss_waits_while_hidden_and_loads_async_when_shown() {
    let mut app = launch_app();
    let session = resumable_session(13, "Brand new");
    let sid = AgentSessionId(uuid::Uuid::parse_str(&session.id).unwrap());
    app.session_id = Some(sid);
    app.show_sessions = false;
    while app.actions_rx.try_recv().is_ok() {}

    // Cache miss while rail is hidden: does NOT spawn discovery.
    app.apply_confirmed_session_title(sid, "Brand new");
    assert!(!app.rail_loading);
    assert!(app.actions_rx.try_recv().is_err());

    // Opening the rail kicks off off-thread discovery through Action::RailSessionsLoaded.
    app.set_sessions_visible(true);
    assert!(app.rail_loading);
    let screen = render_app_to_string(&mut app, 120, 24);
    assert!(screen.contains("Loading sessions"), "{screen}");
    let action = tokio::time::timeout(Duration::from_secs(60), app.actions_rx.recv())
        .await
        .expect("async rail discovery")
        .expect("rail action");
    assert!(matches!(action, Action::RailSessionsLoaded { .. }));

    // Stale RailSessionsLoaded with old title reconciles to confirmed title.
    let mut stale = session;
    stale.title = "Stale disk title".into();
    app.dispatch(Action::RailSessionsLoaded {
        generation: app.rail_refresh_generation,
        title_epoch: 0,
        sessions: vec![stale],
    });
    assert!(!app.rail_loading);
    let screen = render_app_to_string(&mut app, 120, 24);
    assert!(screen.contains("Brand new"), "{screen}");

    // Cache hit updates the rail in-place without scheduling background discovery.
    while app.actions_rx.try_recv().is_ok() {}
    app.apply_confirmed_session_title(sid, "Cached update");
    assert!(!app.rail_loading && !app.rail_dirty);
    assert!(app.actions_rx.try_recv().is_err());
    let screen = render_app_to_string(&mut app, 120, 24);
    assert!(screen.contains("Cached update"), "{screen}");

    // A refresh asked for while one runs starts another one after it.
    app.dispatch(Action::RefreshRailSessions);
    app.dispatch(Action::RefreshRailSessions);
    let first = app.rail_refresh_generation;
    app.dispatch(Action::RailSessionsLoaded {
        generation: first,
        title_epoch: app.session_title_epoch,
        sessions: Vec::new(),
    });
    assert!(app.rail_loading);
    assert_eq!(app.rail_refresh_generation, first + 1);
}

#[test]
fn discovery_preserves_explicit_user_title_and_filters_injected_auto_title() {
    let tmp = tempfile::tempdir().unwrap();
    let bucket = tmp.path().join("bucket");
    std::fs::create_dir_all(&bucket).unwrap();
    let root = PathBuf::from("/workspace/repo");
    let user_id = uuid::Uuid::from_u128(101).to_string();
    let auto_id = uuid::Uuid::from_u128(102).to_string();
    let legacy_id = uuid::Uuid::from_u128(103).to_string();
    let write = |id: &str, title: &str, source: Option<&str>| {
        let mut rec = serde_json::json!({
            "id": id,
            "workspace_root": "/workspace/repo",
            "cwd": "/workspace/repo",
            "git_branch": "main",
            "title": title,
            "client_type": "tui",
            "messages": [{"role": "user", "content": "go"}]
        });
        if let Some(src) = source {
            rec["title_source"] = serde_json::json!(src);
        }
        std::fs::write(bucket.join(format!("{id}.json")), rec.to_string()).unwrap();
    };
    write(&user_id, "Caveat: deployment", Some("user"));
    write(&auto_id, "Caveat: injected", Some("auto"));
    write(&legacy_id, "Caveat: legacy noise", None);

    let found = crate::shell::sessions::discover_for_resume_in(&root, tmp.path(), false);
    let title_of = |id: &str| {
        found
            .sessions
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.title.as_str())
    };
    assert_eq!(title_of(&user_id), Some("Caveat: deployment"));
    assert_eq!(title_of(&auto_id), Some("go"));
    assert_eq!(title_of(&legacy_id), Some("go"));
}
