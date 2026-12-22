use super::*;

fn steer_delivered_event(
    session_id: AgentSessionId,
    turn_id: ocean_agent_sdk::AgentTurnId,
    steer_id: &str,
    text: &str,
) -> Action {
    Action::AgentEvent(Box::new(AgentTurnEvent::SteeringDelivered {
        session_id,
        turn_id,
        steer_id: steer_id.into(),
        text: text.into(),
    }))
}

fn steer_turn_finished_event(
    session_id: AgentSessionId,
    turn_id: ocean_agent_sdk::AgentTurnId,
) -> Action {
    Action::AgentEvent(Box::new(AgentTurnEvent::TurnFinished {
        session_id,
        turn_id,
        status: ocean_agent_sdk::AgentTurnStatus::Completed,
        error: None,
        stop_reason: None,
        model_rounds: None,
        wall_ms: None,
        output_tokens: None,
        input_tokens: None,
        cache_read_tokens: None,
        cache_write_tokens: None,
        total_tokens: None,
        tokens_per_second: None,
        context_usage: None,
    }))
}

#[tokio::test]
async fn steering_delivered_event_marks_bound_session_steer_and_settles_on_turn_end() {
    let mut app = offline_app();
    app.chat.seed_pending_submission_for_test(1);
    let bound = AgentSessionId::new_v4();
    let active_turn = ocean_agent_sdk::AgentTurnId::new_v4();
    app.session_id = Some(bound);
    app.dispatch(Action::TurnAccepted {
        submission_id: 1,
        turn_id: active_turn,
    });
    let generation = app.session_binding_generation;
    let turn_generation = app.chat.steer_turn_generation();

    for (id, text) in [("st-1", "first"), ("st-2", "second")] {
        app.dispatch(Action::SteerFinished {
            session_id: bound,
            binding_generation: generation,
            turn_generation,
            text: text.into(),
            result: Ok(id.into()),
        });
    }

    // A SteeringDelivered with an unknown id on the bound session adds one
    // delivered row with the event's text.
    app.dispatch(steer_delivered_event(
        AgentSessionId::new_v4(),
        active_turn,
        "st-1",
        "first",
    ));
    app.dispatch(steer_delivered_event(
        bound,
        active_turn,
        "st-unknown",
        "other",
    ));
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![
            ("st-1".into(), true),
            ("st-2".into(), true),
            ("st-unknown".into(), false)
        ]
    );
    assert_eq!(app.chat.steer_row_texts_for_test().len(), 3);

    // Matching steer id flips only that line.
    app.dispatch(steer_delivered_event(bound, active_turn, "st-1", "first"));
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![
            ("st-1".into(), false),
            ("st-2".into(), true),
            ("st-unknown".into(), false)
        ]
    );

    // Late TurnFinished from an unrelated turn must NOT settle our pending steer.
    app.dispatch(steer_turn_finished_event(
        bound,
        ocean_agent_sdk::AgentTurnId::new_v4(),
    ));
    assert!(app.chat.is_busy());
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![
            ("st-1".into(), false),
            ("st-2".into(), true),
            ("st-unknown".into(), false)
        ]
    );

    // Authoritative TurnFinished for the active turn settles remaining pending steers.
    app.dispatch(steer_turn_finished_event(bound, active_turn));
    assert!(!app.chat.is_busy());
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![
            ("st-1".into(), false),
            ("st-2".into(), false),
            ("st-unknown".into(), false)
        ]
    );
}

#[tokio::test]
async fn steering_delivered_early_delivery_and_late_acceptance_follow_session_and_turn_scope() {
    let mut app = offline_app();
    let bound = AgentSessionId::new_v4();
    let active_turn = ocean_agent_sdk::AgentTurnId::new_v4();
    app.bind_session(bound);
    app.chat.seed_pending_submission_for_test(1);
    app.dispatch(Action::TurnAccepted {
        submission_id: 1,
        turn_id: active_turn,
    });
    let generation = app.session_binding_generation;
    let first_turn_gen = app.chat.steer_turn_generation();

    // SteeringDelivered arrives before SteerFinished on the bound session.
    app.dispatch(steer_delivered_event(
        bound,
        active_turn,
        "st-early",
        "early",
    ));
    app.dispatch(Action::SteerFinished {
        session_id: bound,
        binding_generation: generation,
        turn_generation: first_turn_gen,
        text: "early".into(),
        result: Ok("st-early".into()),
    });
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![("st-early".into(), false)]
    );

    // Queue a follow-up, finish Turn 1 (auto-starting Turn 2), then deliver
    // a late SteerFinished from Turn 1: it must stay non-pending.
    app.chat.seed_queued_prompt_for_test("next");
    app.dispatch(steer_turn_finished_event(bound, active_turn));
    assert!(app.chat.is_busy());
    app.dispatch(Action::SteerFinished {
        session_id: bound,
        binding_generation: generation,
        turn_generation: first_turn_gen,
        text: "late from turn 1".into(),
        result: Ok("st-late".into()),
    });
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![("st-early".into(), false), ("st-late".into(), false)]
    );

    // Early delivery on this binding must not survive switching to another session.
    app.dispatch(steer_delivered_event(
        bound,
        ocean_agent_sdk::AgentTurnId::new_v4(),
        "st-cross",
        "stale",
    ));
    let other = AgentSessionId::new_v4();
    app.bind_session(other);
    app.chat.seed_pending_submission_for_test(2);
    app.dispatch(Action::SteerFinished {
        session_id: other,
        binding_generation: app.session_binding_generation,
        turn_generation: app.chat.steer_turn_generation(),
        text: "fresh".into(),
        result: Ok("st-cross".into()),
    });
    // The stale event already added its delivered row; our own response
    // reconciles with it instead of adding a duplicate.
    let cross: Vec<_> = app
        .chat
        .steer_pending_flags_for_test()
        .into_iter()
        .filter(|(id, _)| id == "st-cross")
        .collect();
    assert_eq!(cross, vec![("st-cross".to_string(), false)]);
}

#[tokio::test]
async fn steering_delivered_adopted_turn_ignores_late_turn_finished_and_sends_expected_turn_id() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        loop {
            let mut chunk = [0; 4096];
            let n = sock.read(&mut chunk).await.unwrap();
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|s| s == b"\r\n\r\n") {
                let hdr = String::from_utf8_lossy(&buf[..pos]);
                let len: usize = hdr
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap())
                    })
                    .unwrap();
                if buf.len() >= pos + 4 + len {
                    let body: serde_json::Value =
                        serde_json::from_slice(&buf[pos + 4..pos + 4 + len]).unwrap();
                    sock.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 31\r\nConnection: close\r\n\r\n{\"ok\":true,\"steer_id\":\"st-obs\"}")
                        .await
                        .unwrap();
                    return body;
                }
            }
        }
    });

    let mut app = offline_app();
    app.client = DaemonClient::new(&format!("http://{addr}")).unwrap();
    let bound = AgentSessionId::new_v4();
    let observed_turn = ocean_agent_sdk::AgentTurnId::new_v4();
    app.session_id = Some(bound);
    // Observe a remote turn via TurnStarted without seeding a local submission.
    app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
        session_id: bound,
        turn_id: observed_turn,
        model: None,
    })));
    let gen_before = app.chat.steer_turn_generation();

    app.dispatch(Action::Steer {
        text: "check tests".into(),
    });
    let body = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(body["text"], "check tests");
    assert_eq!(body["expected_turn_id"], observed_turn.0.to_string());

    let finished = tokio::time::timeout(Duration::from_secs(5), app.actions_rx.recv())
        .await
        .unwrap()
        .unwrap();
    app.dispatch(finished);
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![("st-obs".into(), true)]
    );

    // Late TurnFinished for a different turn must not settle the observed turn's steers.
    app.dispatch(steer_turn_finished_event(
        bound,
        ocean_agent_sdk::AgentTurnId::new_v4(),
    ));
    assert!(app.chat.is_busy());
    assert_eq!(app.chat.steer_turn_generation(), gen_before);
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![("st-obs".into(), true)]
    );

    // Matching TurnFinished settles the observed turn's pending steers.
    app.dispatch(steer_turn_finished_event(bound, observed_turn));
    assert!(!app.chat.is_busy());
    assert_ne!(app.chat.steer_turn_generation(), gen_before);
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![("st-obs".into(), false)]
    );
}

#[tokio::test]
async fn steering_delivered_bound_session_without_active_turn_id_falls_back_to_queue() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let mut app = offline_app();
    app.client = DaemonClient::new(&format!("http://{addr}")).unwrap();
    app.session_id = Some(AgentSessionId::new_v4());
    app.chat.seed_pending_submission_for_test(1);
    assert_eq!(app.active_request_id, None);

    app.dispatch(Action::Steer {
        text: "wait for turn id".into(),
    });

    assert_eq!(app.status, "steer unavailable · queued for after the turn");
    assert!(app.chat.is_busy());
    assert!(app.chat.steer_pending_flags_for_test().is_empty());
    // Must not send an unscoped POST /steer without expected_turn_id.
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err(),
        "must not dispatch an unscoped steer before active_request_id is known"
    );
}

#[tokio::test]
async fn steering_delivered_late_turn_accepted_preserves_newer_observed_turn_steers() {
    let mut app = offline_app();
    let bound = AgentSessionId::new_v4();
    let turn_a = ocean_agent_sdk::AgentTurnId::new_v4();
    let turn_b = ocean_agent_sdk::AgentTurnId::new_v4();
    app.session_id = Some(bound);
    app.chat.seed_pending_submission_for_test(1);
    let binding_gen = app.session_binding_generation;

    // Turn A starts, receives a steer, and finishes before its HTTP ACK arrives.
    app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
        session_id: bound,
        turn_id: turn_a,
        model: None,
    })));
    let gen_a = app.chat.steer_turn_generation();
    app.dispatch(Action::SteerFinished {
        session_id: bound,
        binding_generation: binding_gen,
        turn_generation: gen_a,
        text: "steer A".into(),
        result: Ok("st-a".into()),
    });
    app.dispatch(steer_turn_finished_event(bound, turn_a));

    // Another client starts Turn B before A's TurnAccepted arrives.
    app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
        session_id: bound,
        turn_id: turn_b,
        model: None,
    })));
    assert_eq!(app.active_request_id, Some(turn_b.0));
    let gen_b = app.chat.steer_turn_generation();
    assert_ne!(gen_b, gen_a);
    // Starting Turn B settles Turn A's pending steer.
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![("st-a".into(), false)]
    );

    // One steer for B completes before A's late ACK; another stays in flight.
    app.dispatch(Action::SteerFinished {
        session_id: bound,
        binding_generation: binding_gen,
        turn_generation: gen_b,
        text: "steer B1".into(),
        result: Ok("st-b1".into()),
    });
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![("st-a".into(), false), ("st-b1".into(), true)]
    );

    // Delayed HTTP TurnAccepted for A must not disturb B's busy state,
    // active_request_id, pending styling, or in-flight steer correlation.
    app.dispatch(Action::TurnAccepted {
        submission_id: 1,
        turn_id: turn_a,
    });
    assert!(app.chat.is_busy());
    assert_eq!(app.active_request_id, Some(turn_b.0));
    assert_eq!(app.chat.steer_turn_generation(), gen_b);
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![("st-a".into(), false), ("st-b1".into(), true)]
    );

    // Outstanding steer response for B still correlates and renders pending.
    app.dispatch(Action::SteerFinished {
        session_id: bound,
        binding_generation: binding_gen,
        turn_generation: gen_b,
        text: "steer B2".into(),
        result: Ok("st-b2".into()),
    });
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![
            ("st-a".into(), false),
            ("st-b1".into(), true),
            ("st-b2".into(), true),
        ]
    );

    // Delivery for B1 clears only B1; TurnFinished(B) settles B2 and busy state.
    app.dispatch(steer_delivered_event(bound, turn_b, "st-b1", "steer B1"));
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![
            ("st-a".into(), false),
            ("st-b1".into(), false),
            ("st-b2".into(), true),
        ]
    );
    app.dispatch(steer_turn_finished_event(bound, turn_b));
    assert!(!app.chat.is_busy());
    assert_eq!(app.active_request_id, None);
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![
            ("st-a".into(), false),
            ("st-b1".into(), false),
            ("st-b2".into(), false),
        ]
    );
}

#[tokio::test]
async fn steering_delivered_late_turn_accepted_settles_if_newer_observed_turn_also_finished() {
    let mut app = offline_app();
    let bound = AgentSessionId::new_v4();
    let turn_a = ocean_agent_sdk::AgentTurnId::new_v4();
    let turn_b = ocean_agent_sdk::AgentTurnId::new_v4();
    app.session_id = Some(bound);
    app.chat.seed_pending_submission_for_test(1);
    let binding_gen = app.session_binding_generation;

    app.dispatch(steer_turn_finished_event(bound, turn_a));
    app.dispatch(Action::AgentEvent(Box::new(AgentTurnEvent::TurnStarted {
        session_id: bound,
        turn_id: turn_b,
        model: None,
    })));
    let gen_b = app.chat.steer_turn_generation();
    app.dispatch(Action::SteerFinished {
        session_id: bound,
        binding_generation: binding_gen,
        turn_generation: gen_b,
        text: "steer B".into(),
        result: Ok("st-b".into()),
    });
    app.dispatch(steer_turn_finished_event(bound, turn_b));

    // Both A and B finished before A's ACK arrived: A's ACK now settles everything.
    app.dispatch(Action::TurnAccepted {
        submission_id: 1,
        turn_id: turn_a,
    });
    assert!(!app.chat.is_busy());
    assert_eq!(app.active_request_id, None);
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![("st-b".into(), false)]
    );
}

#[tokio::test]
async fn steering_delivered_other_session_event_adds_no_row() {
    let mut app = offline_app();
    let bound = AgentSessionId::new_v4();
    let other = AgentSessionId::new_v4();
    app.session_id = Some(bound);

    // The app.rs session filter drops events from a different session before
    // chat state ever sees them.
    app.dispatch(steer_delivered_event(
        other,
        ocean_agent_sdk::AgentTurnId::new_v4(),
        "st-other",
        "from another client's session",
    ));
    assert!(app.chat.steer_pending_flags_for_test().is_empty());

    // The bound session still renders its own deliveries.
    app.dispatch(steer_delivered_event(
        bound,
        ocean_agent_sdk::AgentTurnId::new_v4(),
        "st-mine",
        "mine",
    ));
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![("st-mine".into(), false)]
    );
    assert_eq!(
        app.chat.steer_row_texts_for_test(),
        vec![("st-mine".into(), "mine".into())]
    );
}

#[tokio::test]
async fn steering_delivered_replay_adds_row_once() {
    let mut app = offline_app();
    let bound = AgentSessionId::new_v4();
    let active_turn = ocean_agent_sdk::AgentTurnId::new_v4();
    app.bind_session(bound);
    app.chat.seed_pending_submission_for_test(1);
    app.dispatch(Action::TurnAccepted {
        submission_id: 1,
        turn_id: active_turn,
    });

    // Replay after reconnect: the same delivery twice must keep one row.
    app.dispatch(steer_delivered_event(bound, active_turn, "st-echo", "echo"));
    app.dispatch(steer_delivered_event(bound, active_turn, "st-echo", "echo"));
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![("st-echo".into(), false)]
    );
    assert_eq!(
        app.chat.steer_row_texts_for_test(),
        vec![("st-echo".into(), "echo".into())]
    );
}

#[tokio::test]
async fn steering_delivered_before_steer_finished_keeps_one_row() {
    let mut app = offline_app();
    let bound = AgentSessionId::new_v4();
    let active_turn = ocean_agent_sdk::AgentTurnId::new_v4();
    app.bind_session(bound);
    app.chat.seed_pending_submission_for_test(1);
    app.dispatch(Action::TurnAccepted {
        submission_id: 1,
        turn_id: active_turn,
    });
    let generation = app.session_binding_generation;
    let turn_generation = app.chat.steer_turn_generation();

    // Delivery arrives before the steer's own HTTP acceptance, then the
    // acceptance reconciles with the row already on the transcript.
    app.dispatch(steer_delivered_event(
        bound,
        active_turn,
        "st-early",
        "early",
    ));
    app.dispatch(Action::SteerFinished {
        session_id: bound,
        binding_generation: generation,
        turn_generation,
        text: "early".into(),
        result: Ok("st-early".into()),
    });
    assert_eq!(
        app.chat.steer_pending_flags_for_test(),
        vec![("st-early".into(), false)]
    );
    assert_eq!(
        app.chat.steer_row_texts_for_test(),
        vec![("st-early".into(), "early".into())]
    );
}
