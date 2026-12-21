use chrono::{DateTime, Utc};
use ocean_core::{RoomAgentRun, RoomAgentRunState, RoomKey};
use ocean_store::{RoomStore, SqliteRoomStore};

fn run(
    room_id: &RoomKey,
    run_id: &str,
    agent_id: &str,
    trigger_seq: u64,
    state: RoomAgentRunState,
    now: DateTime<Utc>,
) -> RoomAgentRun {
    RoomAgentRun {
        run_id: run_id.into(),
        room_id: room_id.clone(),
        agent_id: agent_id.into(),
        session_id: format!("session-{run_id}"),
        trigger_seq,
        thread_root_seq: 1,
        state,
        started_at: now,
        updated_at: now,
        summary: None,
        files_changed: Vec::new(),
        tool_count: 0,
        reply_seq: None,
        pending_permission: None,
        answer_seq: None,
        request_id: None,
    }
}

fn store_with_claim(answer_seq: u64) -> (SqliteRoomStore, RoomKey, DateTime<Utc>) {
    let mut store = SqliteRoomStore::open_in_memory().unwrap();
    let room_id = RoomKey::new("evidence-room");
    let now = Utc::now();
    store
        .create(room_id.clone(), "Evidence Room", None, now)
        .unwrap();
    store
        .put_room_agent_run(&run(
            &room_id,
            "parked",
            "helper",
            1,
            RoomAgentRunState::AwaitingReply,
            now,
        ))
        .unwrap();
    store
        .claim_parked_room_agent_run("parked", answer_seq, now)
        .unwrap()
        .unwrap();
    (store, room_id, now)
}

#[test]
fn successor_for_same_room_and_agent_closes_the_parked_run() {
    let (mut store, room_id, now) = store_with_claim(20);
    store
        .put_room_agent_run(&run(
            &room_id,
            "successor",
            "helper",
            20,
            RoomAgentRunState::Thinking,
            now,
        ))
        .unwrap();

    let settled = store
        .settle_room_agent_run_answer_from_evidence("parked", 20, now)
        .unwrap()
        .unwrap();

    assert_eq!(settled.state, RoomAgentRunState::Done);
    assert_eq!(settled.answer_seq, Some(20));
}

#[test]
fn successor_for_different_agent_releases_the_claim() {
    let (mut store, room_id, now) = store_with_claim(30);
    store
        .put_room_agent_run(&run(
            &room_id,
            "other-agent-run",
            "other-agent",
            30,
            RoomAgentRunState::Thinking,
            now,
        ))
        .unwrap();

    let settled = store
        .settle_room_agent_run_answer_from_evidence("parked", 30, now)
        .unwrap()
        .unwrap();

    assert!(settled.state.is_parked());
    assert_eq!(settled.answer_seq, None);
}

#[test]
fn unknown_run_returns_none() {
    let mut store = SqliteRoomStore::open_in_memory().unwrap();

    assert!(store
        .settle_room_agent_run_answer_from_evidence("missing", 40, Utc::now())
        .unwrap()
        .is_none());
}
