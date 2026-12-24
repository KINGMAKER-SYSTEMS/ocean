use super::*;

/// A room agent keeps one session for all its turns, and it only grows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_room_session_keeps_every_row() {
    let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let _restore = TestEnvRestore::capture(&[
        "OCEAN_CONFIG_DIR",
        "OCEAN_MODEL",
        "OCEAN_YOLO",
        "OCEAN_AGENTS_DIR",
        "OCEAN_AUTH_FILE",
        "OCEAN_CODEX_AUTH_FILE",
    ]);
    let tmp = tempfile::tempdir().unwrap();
    let state = crate::tests::isolated_room_fixture_state(&tmp);
    let key = RoomKey::new("long-room-session");
    let total = state.turn_limiter.available_permits();
    let (admission, permit) = admitted_execution_fixture(&state, &tmp, &key).await;
    let id = core_sid(authorized_room_agent_session_id(
        &key,
        "helper",
        admission.generation,
    ));
    let mut seeded =
        ocean_agent::StoredSession::new_with_route(id, "fake-ok".into(), "fake".into());
    seeded.messages = (0..250)
        .map(|row| ocean_protocol::Message::user_text(format!("row {row}")))
        .collect();
    let before = serde_json::to_value(&seeded.messages).unwrap();
    state.runtime.save_session_for_test(seeded);

    let queued = spawn_room_agent_turn(
        state.clone(),
        admission,
        permit,
        RoomParticipant {
            id: "helper".into(),
            kind: RoomParticipantKind::Agent,
            display_name: "Helper".into(),
        },
        SCHEDULED_TURN_SEQ,
        None,
        Uuid::new_v4(),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(core_sid(queued.session_id), id);
    wait_for_room_terminal(&state, queued.request_id, total).await;

    let after = state.runtime.session_write_for_test(id).messages;
    assert_eq!(after.len(), 252);
    assert_eq!(serde_json::to_value(&after[..250]).unwrap(), before);
}
