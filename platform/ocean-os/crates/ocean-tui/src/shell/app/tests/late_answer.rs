use super::*;
use crate::shell::client::tests::{client_of, health, turn_answer};

/// A restart can end a turn whose first answer got lost, and then no stream tells
/// of its end.
#[tokio::test]
async fn a_turn_that_ended_unheard_has_its_session_read_again() {
    for (finished_before, queued) in [(false, false), (true, false), (true, true)] {
        let mut app = offline_app();
        let session_id = AgentSessionId(uuid::Uuid::from_u128(1));
        let turn_id = uuid::Uuid::from_u128(2);
        app.session_id = Some(session_id);
        app.chat.seed_pending_submission_for_test(7);
        if queued {
            app.chat.seed_queued_prompt_for_test("the next message");
        }
        if finished_before {
            app.dispatch(finished_agent_event(session_id, turn_id));
        }
        app.dispatch(Action::TurnAccepted {
            submission_id: 7,
            turn_id: ocean_agent_sdk::AgentTurnId(turn_id),
        });
        app.dispatch(Action::TurnEndedUnheard {
            submission_id: 7,
            session_id,
        });
        let reads = app.compacting_session == Some(session_id);
        assert_eq!(reads, !finished_before);
        // The next message is on its way, and its session stays as it is.
        assert_eq!(app.chat.has_pending_turn_submission(), queued || reads);
        assert_eq!(app.pending_permission_submit.is_some(), queued);
    }
}

#[tokio::test]
async fn a_message_whose_answer_got_lost_goes_again_under_its_id() {
    let mut ended = turn_answer(true, None);
    ended["repeated"] = true.into();
    ended["status"] = "failed".into();
    let unavailable = ("503 Service Unavailable", serde_json::json!({}));
    let (client, mut daemon) = client_of(vec![
        health(5),
        None,
        health(5),
        Some(("200 OK", ended)),
        Some(unavailable),
    ])
    .await;
    let mut app = offline_app();
    app.client = client;
    let session_id = AgentSessionId(uuid::Uuid::from_u128(41));
    app.session_id = Some(session_id);
    app.chat.seed_pending_submission_for_test(7);
    app.dispatch(Action::SubmitPrompt {
        submission_id: 7,
        prompt: "a prompt".into(),
    });
    let requests = loop {
        tokio::select! {
            requests = &mut daemon => break requests.unwrap(),
            Some(action) = app.actions_rx.recv() => app.dispatch(action),
        }
    };
    let (_, first) = &requests[1];
    assert!(first["message_id"].is_string(), "{first}");
    assert_eq!(first, &requests[3].1);
    // The turn has ended, so its session is read.
    let read = format!("get /v1/sessions/{session_id}/sync?limit=200 http/1.1");
    assert_eq!(requests[4].0, read);
}
