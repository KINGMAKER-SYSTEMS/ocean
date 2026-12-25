use super::*;
use crate::shell::{action::CompactFailure, client::tests::client_of};
use ocean_core::SessionSyncResponse;
use serde_json::json;

const CHAT: AgentSessionId = AgentSessionId(uuid::Uuid::from_u128(1));

fn window(texts: &[&str]) -> serde_json::Value {
    let transcript = texts.iter();
    let transcript = transcript.map(|text| json!({"role": "assistant", "text": text}));
    json!({
        "id": CHAT, "created_ms": 1, "updated_ms": 1, "model": "fake-ok", "provider": "fake",
        "turns": 9, "title": "", "state": "stored", "resumable": true,
        "transcript_start": "4-1", "has_older": true,
        "transcript": transcript.collect::<Vec<_>>(),
    })
}

/// What the daemon says while a turn runs in the chat.
fn running() -> SessionSyncResponse {
    serde_json::from_value(json!({
        "ok": false, "session_id": CHAT, "fence": {"event_id": uuid::Uuid::from_u128(9)},
        "window": window(&["finished so far"]),
        "error": "session has an active operation; try again shortly",
    }))
    .unwrap()
}

/// `app` has asked what the chat holds.
fn opening(app: &mut App) {
    app.show_session(CHAT);
    app.spawn_session_activity_probe(CHAT, app.session_binding_generation, 0, false, false);
}

fn answer(app: &mut App, result: Result<SessionSyncResponse, CompactFailure>) {
    app.dispatch(Action::SessionActivityProbeFinished {
        session_id: CHAT,
        binding_generation: app.session_binding_generation,
        probe_generation: app.session_activity_probe_generation,
        after_busy_rejection: false,
        active_was_observed: false,
        result,
    });
}

fn unreachable() -> CompactFailure {
    CompactFailure {
        message: "session sync failed: connection refused".into(),
        transcript_may_have_changed: true,
    }
}

#[tokio::test]
async fn nothing_is_sent_into_a_chat_before_it_is_shown() {
    let mut app = offline_app();
    opening(&mut app);
    app.chat.seed_pending_submission_for_test(7);
    app.dispatch(Action::SubmitPrompt {
        submission_id: 7,
        prompt: "too early".into(),
    });
    assert_eq!(app.chat.composer_text(), "too early");
    assert!(!app.chat.is_busy());

    let mut synced = sync_success(CHAT, "without the calls", 9);
    synced.window = serde_json::from_value(window(&["the whole story"])).unwrap();
    answer(&mut app, Ok(synced));
    assert_eq!(app.opening, Opening::Done);
    let shown = app.chat.last_reply_for_test();
    assert_eq!(shown.as_deref(), Some("the whole story"));
    assert_eq!(app.chat.composer_text(), "too early");
}

#[tokio::test]
async fn a_chat_is_not_compacted_before_it_is_shown() {
    let mut app = offline_app();
    opening(&mut app);
    app.dispatch(Action::CompactSession);
    assert_eq!(app.status, "wait for the chat to open before compacting");
    answer(&mut app, Ok(sync_success(CHAT, "the whole story", 9)));
    assert_eq!(app.opening, Opening::Done);
    app.dispatch(Action::CompactSession);
    assert_eq!(app.compacting_session, Some(CHAT));
}

#[tokio::test]
async fn a_running_chat_shows_what_it_has_and_waits_for_the_rest() {
    let mut app = offline_app();
    opening(&mut app);
    let (probe, stream) = (app.session_activity_probe_generation, app.stream_generation);
    answer(&mut app, Ok(running()));
    assert_eq!(app.opening, Opening::Done);
    let shown = app.chat.last_reply_for_test();
    assert_eq!(shown.as_deref(), Some("finished so far"));
    assert!(app.chat.is_busy());
    // Events go on from the fence, and the end of the turn is waited for.
    assert_ne!(app.stream_generation, stream);
    assert_ne!(app.session_activity_probe_generation, probe);
}

#[tokio::test]
async fn a_chat_that_opened_without_a_daemon_is_read_when_there_is_one() {
    let mut app = offline_app();
    opening(&mut app);
    answer(&mut app, Err(unreachable()));
    assert_eq!(app.opening, Opening::FromFile);
    let probe = app.session_activity_probe_generation;
    app.dispatch(Action::HealthRecovered(HealthSource::Daemon));
    assert_eq!(app.session_activity_probe_generation, probe);
    app.dispatch(Action::HealthRecovered(HealthSource::Sse));
    assert_eq!(app.opening, Opening::Asked);
    assert_ne!(app.session_activity_probe_generation, probe);
}

#[tokio::test]
async fn a_new_chat_does_not_wait_for_the_one_before() {
    let mut app = offline_app();
    opening(&mut app);
    app.dispatch(Action::NewSession);
    assert_eq!(app.opening, Opening::Done);
}

#[tokio::test]
async fn a_chat_that_opens_is_asked_for_also_while_a_turn_runs_in_it() {
    let conflict = serde_json::to_value(running()).unwrap();
    let (client, daemon) = client_of(vec![Some(("409 Conflict", conflict))]).await;
    let opened = client.open_session(CHAT).await.unwrap();
    assert_eq!(opened, running());
    let asked = format!("get /v1/sessions/{CHAT}/sync?limit=200&running=true http/1.1");
    assert_eq!(daemon.await.unwrap()[0].0, asked);
}

#[tokio::test]
async fn earlier_messages_come_in_front_of_their_own_chat_only() {
    let mut app = offline_app();
    app.session_id = Some(CHAT);
    app.install_running_session(&running());
    let before = running().window.unwrap().transcript_start.unwrap();
    let refused = json!({"ok": false, "error": "session could not be read"});
    let mut page = window(&["earlier"]);
    page["has_older"] = false.into();
    let page = json!({"ok": true, "session": page});
    for (answer, said) in [
        (
            ("500 Internal Server Error", refused),
            "session could not be read",
        ),
        (("200 OK", page), ""),
    ] {
        let (client, daemon) = client_of(vec![Some(answer)]).await;
        app.client = client;
        app.set_notice(String::new());
        app.load_older(before);
        let loaded = loop {
            let action = app.actions_rx.recv().await.unwrap();
            if matches!(action, Action::OlderLoaded { .. }) {
                break action;
            }
        };
        let asked = format!("get /v1/sessions/{CHAT}?limit=200&before=4-1 http/1.1");
        assert_eq!(daemon.await.unwrap()[0].0, asked);

        app.session_id = Some(AgentSessionId::new_v4());
        app.dispatch(loaded.clone());
        assert!(app.status.is_empty(), "another chat is open");
        app.session_id = Some(CHAT);
        app.dispatch(loaded);
        assert_eq!(app.status.is_empty(), said.is_empty());
        assert!(app.status.contains(said), "{}", app.status);
    }
    // The page is there, so nothing waits for it any more.
    assert!(!app.chat.load_older(before, None));
}
