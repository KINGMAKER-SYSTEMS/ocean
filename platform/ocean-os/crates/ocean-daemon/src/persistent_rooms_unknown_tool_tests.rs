#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn room_agent_unknown_tool_refuses_turn_and_valid_list_is_exact() {
    let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let _env = TestEnvRestore::capture(&[
        "OCEAN_AUTH_FILE",
        "OCEAN_CODEX_AUTH_FILE",
        "OCEAN_CONFIG_DIR",
        "OCEAN_MODEL",
        "OCEAN_YOLO",
        "OCEAN_AGENTS_DIR",
    ]);
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut state = crate::tests::isolated_room_fixture_state(&tmp);
    let seen = crate::tests::capture_sent_tools(&mut state);
    let agents_root = tmp.path().join("agents");
    std::env::set_var("OCEAN_AGENTS_DIR", &agents_root);
    let model = ocean_runtime::FAKE_TOOL_MODEL;
    let key = RoomKey::new("unknown-tool-profile");
    create_mention_room(&state, &key);
    join_human(&state, &key);

    // `read` is a real tool outside the room's ceiling: removed, not unknown.
    for (agent, tools) in [
        ("good", "'read', 'room_post_update', 'room_ask'"),
        ("partly", "'room_ask', 'raed'"),
    ] {
        write_agent_fixture(
            &agents_root,
            agent,
            &format!("model = '{model}'\ntools = [{tools}]\n"),
            None,
        );
        let (status, _) = room_join(
            State(state.clone()),
            Path(key.as_str().into()),
            Json(RoomJoinRequest {
                id: agent.into(),
                display_name: agent.into(),
                kind: RoomParticipantKind::Agent,
                owner_id: Some("human".into()),
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let generation = authorize_room_agent_fixture(
            &state,
            &key,
            agent,
            ActivationPolicy::Mention,
            ContextPolicy::InvocationOnly,
        );
        let (admission, _permit) = room_agent_authority::admit_room_agent(
            &state,
            &key,
            agent,
            agent,
            AdmissionTrigger::Mention,
        )
        .await
        .unwrap();
        let control = room_agent_authority::apply_admission_to_control(
            ocean_agent::PromptControl::yolo(true),
            &admission,
            &state.runtime,
        );
        let session_id = authorized_room_agent_session_id(&key, agent, generation);
        let trigger = with_rooms(&state, |store| store.transcript(&key, None))
            .unwrap()
            .last()
            .unwrap()
            .seq;
        let cwd = crate::tests::canonical_test_workspace(tmp.path());
        let tracker = Arc::new(Mutex::new(
            crate::room_agent_runs::RunTracker::start(
                state.clone(),
                key.clone(),
                agent,
                session_id,
                Uuid::new_v4(),
                Some(trigger),
                Some(trigger),
                cwd.clone(),
            )
            .expect("durable run"),
        ));
        let tools = crate::room_tools::room_turn_tools(crate::room_tools::RoomTurnBinding {
            state: state.clone(),
            admission: admission.clone(),
            session_id,
            cancel: CancellationToken::new(),
            thread_root: Some(trigger),
            tracker,
        });
        let control = control.with_room_turn_tools(
            state
                .runtime
                .admit_room_turn_tools(&admission, tools)
                .unwrap(),
        );
        let result = state
            .runtime
            .prompt(
                ocean_core::PromptRequest {
                    prompt: "inspect".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: Some(1),
                    yolo: true,
                    cwd,
                    project_id: None,
                    client_type: Some("room".into()),
                    decision_token: None,
                },
                control,
            )
            .await;
        let mut sent = std::mem::take(&mut *seen.lock().unwrap());
        if agent == "good" {
            assert!(result.ok, "{}", result.stderr);
            assert_eq!(sent.len(), 1);
            sent[0].sort();
            assert_eq!(sent[0], ["room_ask", "room_post_update"]);
        } else {
            assert!(!result.ok);
            for part in [r#"agent "partly""#, r#"{"raed"}"#] {
                assert!(result.stderr.contains(part), "{}", result.stderr);
            }
            assert!(sent.is_empty(), "no request may reach the provider");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn room_agent_empty_tools_sends_exactly_no_tools() {
    let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let _env = TestEnvRestore::capture(&[
        "OCEAN_AUTH_FILE",
        "OCEAN_CODEX_AUTH_FILE",
        "OCEAN_CONFIG_DIR",
        "OCEAN_MODEL",
        "OCEAN_YOLO",
        "OCEAN_AGENTS_DIR",
    ]);
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut state = crate::tests::isolated_room_fixture_state(&tmp);
    let seen = crate::tests::capture_sent_tools(&mut state);
    let agents_root = tmp.path().join("agents");
    std::env::set_var("OCEAN_AGENTS_DIR", &agents_root);
    let model = ocean_runtime::FAKE_TOOL_MODEL;
    let key = RoomKey::new("empty-tools-profile");
    create_mention_room(&state, &key);
    join_human(&state, &key);

    // Explicit `tools = []`: every tool is disabled, including the room tools
    // that the admitted turn handles below would otherwise add.
    let agent = "silent";
    write_agent_fixture(
        &agents_root,
        agent,
        &format!("model = '{model}'\ntools = []\n"),
        None,
    );
    let (status, _) = room_join(
        State(state.clone()),
        Path(key.as_str().into()),
        Json(RoomJoinRequest {
            id: agent.into(),
            display_name: agent.into(),
            kind: RoomParticipantKind::Agent,
            owner_id: Some("human".into()),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let generation = authorize_room_agent_fixture(
        &state,
        &key,
        agent,
        ActivationPolicy::Mention,
        ContextPolicy::InvocationOnly,
    );
    let (admission, _permit) = room_agent_authority::admit_room_agent(
        &state,
        &key,
        agent,
        agent,
        AdmissionTrigger::Mention,
    )
    .await
    .unwrap();
    let control = room_agent_authority::apply_admission_to_control(
        ocean_agent::PromptControl::yolo(true),
        &admission,
        &state.runtime,
    );
    let session_id = authorized_room_agent_session_id(&key, agent, generation);
    let trigger = with_rooms(&state, |store| store.transcript(&key, None))
        .unwrap()
        .last()
        .unwrap()
        .seq;
    let cwd = crate::tests::canonical_test_workspace(tmp.path());
    let tracker = Arc::new(Mutex::new(
        crate::room_agent_runs::RunTracker::start(
            state.clone(),
            key.clone(),
            agent,
            session_id,
            Uuid::new_v4(),
            Some(trigger),
            Some(trigger),
            cwd.clone(),
        )
        .expect("durable run"),
    ));
    let tools = crate::room_tools::room_turn_tools(crate::room_tools::RoomTurnBinding {
        state: state.clone(),
        admission: admission.clone(),
        session_id,
        cancel: CancellationToken::new(),
        thread_root: Some(trigger),
        tracker,
    });
    let control = control.with_room_turn_tools(
        state
            .runtime
            .admit_room_turn_tools(&admission, tools)
            .unwrap(),
    );
    let result = state
        .runtime
        .prompt(
            ocean_core::PromptRequest {
                prompt: "inspect".into(),
                images: None,
                request_id: None,
                session_id: None,
                create_if_missing: true,
                max_turns: Some(1),
                yolo: true,
                cwd,
                project_id: None,
                client_type: Some("room".into()),
                decision_token: None,
            },
            control,
        )
        .await;
    let sent = std::mem::take(&mut *seen.lock().unwrap());
    assert!(result.ok, "{}", result.stderr);
    assert_eq!(sent, vec![Vec::<String>::new()]);
}
