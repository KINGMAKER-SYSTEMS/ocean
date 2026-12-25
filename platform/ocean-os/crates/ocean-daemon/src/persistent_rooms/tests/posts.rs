//! A post with an id of the sender's own, what a shared room says about a reply,
//! and what is left of a message that was refused.

use super::*;

const ID: &str = "0b7f4c9e-6f0a-4c38-9a53-0d1c2b3a4e5f";

/// A room with the owner in it, shared or not.
fn room(state: &AppState, shared: bool) -> RoomKey {
    let key = RoomKey::new("studio");
    let owner = daemon_owner(state).unwrap().participant_id;
    state
        .rooms
        .write(|store| {
            store.create(key.clone(), "Studio", None, Utc::now())?;
            let member = RoomParticipant {
                id: owner.clone(),
                display_name: "Owner".into(),
                kind: RoomParticipantKind::Human,
            };
            store.add_participant(&key, member, Utc::now())?;
            if shared {
                store.install_room_credential(&key, "bearer", &owner)?;
                store.update_room_access_safe(&key, Some(RoomAccessState::Live), None, None)?;
            }
            Ok::<_, ocean_store::RoomStoreError>(())
        })
        .unwrap();
    key
}

async fn ask(state: &AppState, path: &str, body: Value) -> (StatusCode, Value) {
    let request = axum::http::Request::post(format!("/v1/rooms/persistent/studio/{path}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let answer = crate::room_routes()
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = answer.status();
    let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes);
    (status, body.unwrap_or_default())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_post_with_an_id_is_one_message_however_often_it_is_sent() {
    let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let state = fake_convene_state(&tmp);
    let key = room(&state, false);
    let post = |text: &str| json!({ "body": text, "message_id": ID });

    let (status, first) = ask(&state, "messages", post("hello")).await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(first["repeated"], Value::Null);

    let (status, again) = ask(&state, "messages", post("hello")).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["repeated"], true);
    assert_eq!(again["message"], first["message"]);
    assert_eq!(
        again["triggers_fired"],
        Value::Null,
        "nobody is woken again"
    );

    let (status, other) = ask(&state, "messages", post("something else")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(other["error"], "message_id_conflict");

    // Without an id, the same text twice is two messages, as before.
    for _ in 0..2 {
        let (status, _) = ask(&state, "messages", json!({ "body": "hello" })).await;
        assert_eq!(status, StatusCode::CREATED);
    }
    let (status, _) = ask(
        &state,
        "messages",
        json!({ "body": "x", "message_id": "1" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let messages = state
        .rooms
        .read(|store| store.transcript(&key, None))
        .unwrap();
    let texts = messages
        .iter()
        .filter(|message| message.kind == RoomMessageKind::Message)
        .count();
    assert_eq!(texts, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_room_queues_a_message_once_and_says_when_it_drops_the_thread() {
    let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let state = fake_convene_state(&tmp);
    let key = room(&state, true);
    let post = |text: &str| json!({ "body": text, "message_id": ID });

    let (status, first) = ask(&state, "messages", post("hello")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    assert_eq!(first["access"]["outbox"][0]["client_event_id"], ID);
    assert_eq!(first["repeated"], Value::Null);
    assert_eq!(first["thread_dropped"], Value::Null);

    let (status, again) = ask(&state, "messages", post("hello")).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(again["repeated"], true);
    let (status, other) = ask(&state, "messages", post("something else")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(other["error"], "message_id_conflict");

    let reply = json!({ "body": "a reply", "thread_parent_seq": 0 });
    let (status, reply) = ask(&state, "messages", reply).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(reply["thread_dropped"], true);

    // The others would only see that a message could not be shown.
    let (status, large) = ask(&state, "messages", json!({ "body": "\n".repeat(30_000) })).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(large["error"], "message_too_large");
    let pending = state
        .rooms
        .read(|store| store.pending_outbox(&key))
        .unwrap();
    assert_eq!(pending.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_refused_message_can_be_discarded() {
    let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let state = fake_convene_state(&tmp);
    let key = room(&state, true);
    let mut hints = state
        .rooms
        .wakes()
        .watch_only(&key, |hint| *hint == RoomHint::Access);
    ask(
        &state,
        "messages",
        json!({ "body": "hello", "message_id": ID }),
    )
    .await;
    let item = json!({ "client_event_id": ID });

    let (status, refusal) = ask(&state, "outbox/discard", item.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "it may have been sent");
    assert_eq!(refusal["code"], "outbox_item_not_failed");

    state
        .rooms
        .write(|store| store.fail_outbox_pending(&key, ID))
        .unwrap();
    while hints.waiting().is_some() {}
    let (status, answer) = ask(&state, "outbox/discard", item.clone()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["access"]["outbox"], Value::Null);
    assert!(hints.waiting().is_some(), "other windows hear it");

    let (status, gone) = ask(&state, "outbox/discard", item).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(gone["code"], "outbox_item_not_found");
    for wrong in [json!({}), json!({ "client_event_id": " " }), json!([1])] {
        let (status, answer) = ask(&state, "outbox/discard", wrong).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(answer["code"], "invalid_discard_request");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_names_the_level_of_posts_and_the_rooms_that_are_behind() {
    let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let state = fake_convene_state(&tmp);
    let key = room(&state, true);
    let health = || async {
        let Json(health) = crate::health(State(state.clone())).await;
        serde_json::to_value(health).unwrap()
    };
    assert_eq!(health().await["room_messages"], 1);
    assert_eq!(health().await["rooms_behind"], json!([]));

    // This daemon has no address of a relay.
    state.room_federation.startup().await;
    let behind = &health().await["rooms_behind"];
    assert_eq!(behind[0]["room"], "studio");
    assert_eq!(behind[0]["reason"], "relay_not_configured");
    assert!(behind[0]["since"].is_string());
    assert_eq!(behind.as_array().unwrap().len(), 1);

    // A room that is closed waits for nothing.
    state.room_federation.stop_room(&key).await;
    assert_eq!(health().await["rooms_behind"], json!([]));
}
