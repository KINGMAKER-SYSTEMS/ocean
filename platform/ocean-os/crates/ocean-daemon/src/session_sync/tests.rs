use super::*;
use crate::tests::fake_convene_state;
use ocean_agent_sdk::{AgentTurnEvent, AgentTurnId};
use ocean_core::NOTICE_ROLE;
use serde_json::json;

fn text(text: &str) -> serde_json::Value {
    json!([{"type": "text", "text": text}])
}

/// A saved chat with a failed command and a switch to another login.
fn saved_chat(config: &tempfile::TempDir) -> SessionId {
    let id = SessionId::new_v4();
    let folder = config.path().join("sessions").join("fixture");
    std::fs::create_dir_all(&folder).unwrap();
    let assistant = |content: serde_json::Value| {
        json!({
            "role": "assistant", "api": "anthropic-messages", "provider": "fake",
            "model": "fake-ok", "usage": {}, "stop_reason": "stop", "timestamp": 2,
            "content": content,
        })
    };
    let session = json!({
        "id": id, "created_ms": 1, "updated_ms": 5, "model": "fake-ok", "provider": "fake",
        "last_turn_status": "failed", "last_turn_error": "overloaded",
        "durable_turn": {
            "request_id": uuid::Uuid::from_u128(7), "started_ms": 1, "finished_ms": 5,
            "prompt": "build it",
        },
        "notices": [{"row": 1, "text": "another login"}],
        "messages": [
            {"role": "user", "content": text("build it"), "timestamp": 1},
            assistant(json!([
                {"type": "toolCall", "id": "1", "name": "bash", "arguments": {"command": "make"}},
            ])),
            {
                "role": "toolResult", "tool_call_id": "1", "tool_name": "bash",
                "content": text("no rule"), "is_error": true, "timestamp": 3,
            },
            assistant(text("It does not build.")),
        ],
    });
    let file = folder.join(format!("{id}.json"));
    std::fs::write(file, session.to_string()).unwrap();
    id
}

async fn ask(
    state: &AppState,
    id: SessionId,
    query: SyncQuery,
) -> (StatusCode, SessionSyncResponse) {
    let (status, Json(answer)) = session_sync(State(state.clone()), Path(id), Query(query)).await;
    (status, answer)
}

fn opening(running: bool) -> SyncQuery {
    SyncQuery {
        limit: Some(50),
        running,
    }
}

#[tokio::test]
async fn a_chat_opens_with_its_calls_its_notices_and_how_it_ended() {
    let config = tempfile::tempdir().unwrap();
    let state = fake_convene_state(&config);
    let id = saved_chat(&config);
    let (status, answer) = ask(&state, id, opening(false)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(answer.ok && answer.fence.is_some());
    let snapshot = answer.snapshot.unwrap();
    assert!(snapshot.transcript.iter().all(|entry| entry.call.is_none()));

    let window = answer.window.unwrap();
    let rows: Vec<_> = window
        .transcript
        .iter()
        .map(|entry| (entry.role.as_str(), entry.text.as_str(), entry.call))
        .collect();
    assert_eq!(
        rows,
        [
            ("user", "build it", None),
            (NOTICE_ROLE, "another login", None),
            ("assistant", "", None),
            ("tool", "no rule", Some(0)),
            ("assistant", "It does not build.", None),
        ]
    );
    let call = &window.tool_context[0];
    assert_eq!(call.arguments, Some(json!({"command": "make"})));
    assert_eq!(window.state, ocean_core::SessionRunState::Errored);
    assert_eq!(window.last_turn_error.as_deref(), Some("overloaded"));

    // Whoever does not ask for it gets what earlier versions sent.
    let (_, plain) = ask(&state, id, SyncQuery::default()).await;
    assert!(plain.ok && plain.window.is_none());
}

#[tokio::test]
async fn a_running_chat_shows_what_is_saved_and_the_place_to_go_on_from() {
    let config = tempfile::tempdir().unwrap();
    let state = fake_convene_state(&config);
    let id = saved_chat(&config);
    let turn = state.runtime.try_session_operation(id).unwrap();

    for query in [SyncQuery::default(), opening(false)] {
        let (status, answer) = ask(&state, id, query).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(answer.window.is_none() && answer.fence.is_none());
    }
    let (status, answer) = ask(&state, id, opening(true)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(!answer.ok && answer.snapshot.is_none());
    assert!(answer
        .error
        .unwrap()
        .contains("session has an active operation"));
    assert_eq!(answer.window.unwrap().tool_context.len(), 1);

    let session_id = AgentSessionId(id);
    state.agent_events.emit(AgentTurnEvent::AssistantTextDelta {
        session_id,
        turn_id: AgentTurnId(uuid::Uuid::from_u128(7)),
        delta: "after".into(),
    });
    let fence = answer.fence.unwrap().event_id.unwrap();
    let (after, _) = state
        .agent_events
        .subscribe_with_replay_checked(fence, Some(session_id));
    assert_eq!(after.ok().unwrap().len(), 1);
    drop(turn);

    let nobody = SessionId::new_v4();
    let (status, _) = ask(&state, nobody, opening(true)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
