use std::sync::Arc;

use axum::{body::Body, http::Request, Router};
use http_body_util::BodyExt;
use ocean_agent::dead_disk::DeadDisk;
use ocean_core::SavedNote;
use tower::ServiceExt;
use uuid::Uuid;

use super::*;
use crate::{
    app_router,
    tests::{fake_convene_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK},
    AllowedHosts, BrowserOrigins,
};

const OWNER: (&str, &str) = ("x-ocean-operator", "test-room-operator");

/// With a store in `folder` or without one.
async fn state_in(folder: &tempfile::TempDir, store: bool) -> AppState {
    let _lock = AUTO_CONVENE_ENV_LOCK.lock().await;
    let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
    let mut state = fake_convene_state(folder);
    if store {
        let runtime = AgentRuntime::with_config_dir(folder.path().into()).unwrap();
        state.runtime = Arc::new(runtime.with_extensions(None).await);
    }
    state
}

/// The production routes.
fn routes(state: AppState) -> Router {
    app_router(BrowserOrigins::default(), AllowedHosts::default(), true).with_state(state)
}

async fn daemon(folder: &tempfile::TempDir, store: bool) -> Router {
    routes(state_in(folder, store).await)
}

async fn send(app: &Router, headers: &[(&str, &str)], route: &str, body: Value) -> (u16, Value) {
    let (method, path) = route.split_once(' ').unwrap();
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::from(body.to_string())).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

async fn find(app: &Router, question: &str) -> Vec<SavedNote> {
    let route = format!("GET /v1/memory{question}");
    let (status, mut answer) = send(app, &[], &route, json!({})).await;
    assert_eq!(status, 200, "{answer}");
    serde_json::from_value(answer["memories"].take()).unwrap()
}

#[tokio::test]
async fn the_owner_saves_finds_and_forgets_a_note() {
    let folder = tempfile::tempdir().unwrap();
    let app = daemon(&folder, true).await;
    let work = tempfile::tempdir().unwrap();
    let save = async |text: &str, cwd: Value| {
        let body = json!({ "text": text, "cwd": cwd });
        send(&app, &[OWNER], "POST /v1/memory", body).await
    };
    // A folder of no project.
    let (status, saved) = save("Phones are charged at night.", json!(work.path())).await;
    assert_eq!((status, &saved["result"]), (200, &json!("saved")));
    assert_eq!(saved["memory"]["project"], Value::Null);
    let (_, again) = save(" Phones are charged  at night.", Value::Null).await;
    assert_eq!(again["result"], json!("known"));
    let (_, close) = save("Phones are charged at noon.", Value::Null).await;
    assert_eq!(close["result"], json!("similar"));
    assert_eq!(close["memory"], saved["memory"]);
    save("Deploys take an hour.", Value::Null).await;

    assert_eq!(find(&app, "").await.len(), 2);
    let found = find(&app, "?q=charging%20pho").await;
    let texts: Vec<_> = found.iter().map(|note| &note.text).collect();
    assert_eq!(texts, ["Phones are charged at night."]);
    assert!(find(&app, "?q=zebra").await.is_empty());

    let SavedNote { id, revision, .. } = &found[0];
    let forget = format!("POST /v1/memory/{id}/forget");
    let other = json!({ "revision": revision + 1 });
    let (status, answer) = send(&app, &[OWNER], &forget, other).await;
    assert_eq!((status, &answer["error"]), (409, &json!("note_changed")));
    let seen = json!({ "revision": revision });
    assert_eq!(send(&app, &[OWNER], &forget, seen.clone()).await.0, 200);
    let (status, answer) = send(&app, &[OWNER], &forget, seen).await;
    assert_eq!((status, &answer["error"]), (404, &json!("note_not_found")));
    assert_eq!(find(&app, "").await.len(), 1);
}

#[tokio::test]
async fn nothing_changes_without_the_owner_or_a_usable_note() {
    let folder = tempfile::tempdir().unwrap();
    let app = daemon(&folder, true).await;
    let text = json!({ "text": "Phones are charged at night." });
    send(&app, &[OWNER], "POST /v1/memory", text).await;
    let before = find(&app, "").await;
    let forget = format!("POST /v1/memory/{}/forget", before[0].id);
    for (route, body) in [
        (
            "POST /v1/memory",
            json!({ "text": "Deploys take an hour." }),
        ),
        (&*forget, json!({ "revision": 1 })),
        (
            "POST /v1/memory/outcome",
            json!({ "session_id": Uuid::nil(), "result": "merged" }),
        ),
    ] {
        for (headers, expected) in [
            (vec![], 503),
            (vec![("x-ocean-operator", "wrong")], 403),
            (vec![OWNER, ("cookie", "a=b")], 403),
            (vec![OWNER, ("origin", "https://evil.example")], 403),
        ] {
            let (status, answer) = send(&app, &headers, route, body.clone()).await;
            assert_eq!(status, expected, "{route} {headers:?} {answer}");
        }
    }
    for (body, code) in [
        (json!({}), "invalid_request"),
        (json!({ "text": "a", "kind": "b" }), "invalid_request"),
        (json!({ "text": " " }), "note_refused"),
        (json!({ "text": "a".repeat(4_001) }), "note_refused"),
        (
            json!({ "text": "password: hunter2" }),
            "note_has_a_credential",
        ),
        (json!({ "text": "a", "cwd": "work" }), "folder_not_found"),
        (
            json!({ "text": "a", "cwd": "/no/such" }),
            "folder_not_found",
        ),
    ] {
        let (status, answer) = send(&app, &[OWNER], "POST /v1/memory", body).await;
        assert_eq!((status, &answer["error"]), (400, &json!(code)), "{answer}");
    }
    assert_eq!(find(&app, "").await, before);
}

/// The note would belong to the project there, and nobody can tell which one that is.
#[tokio::test]
async fn a_note_for_a_disk_that_does_not_answer_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let app = daemon(&folder, true).await;
    let work = folder.path().join("silent-notes");
    std::fs::create_dir(&work).unwrap();
    let disk = DeadDisk::with("/silent-notes");
    let note = json!({ "text": "Phones are charged at night.", "cwd": work });
    for _ in 0..2 {
        let (status, answer) = send(&app, &[OWNER], "POST /v1/memory", note.clone()).await;
        let error = json!("folder_does_not_answer");
        assert_eq!((status, &answer["error"]), (503, &error), "{answer}");
    }
    assert_eq!(disk.looks().0, 1, "nobody waits for it again");
    assert!(find(&app, "").await.is_empty());
}

/// No list is not an empty one.
#[tokio::test]
async fn a_store_that_does_not_open_is_an_error() {
    let folder = tempfile::tempdir().unwrap();
    let app = daemon(&folder, false).await;
    let (status, answer) = send(&app, &[], "GET /v1/memory", json!({})).await;
    assert_eq!((status, &answer["error"]), (500, &json!(UNAVAILABLE)));
    let note = json!({ "text": "Deploys take an hour." });
    let (status, answer) = send(&app, &[OWNER], "POST /v1/memory", note).await;
    assert_eq!((status, &answer["message"]), (500, &json!(UNAVAILABLE)));
}

#[tokio::test]
async fn an_outcome_is_taken_when_the_chat_is_free() {
    let folder = tempfile::tempdir().unwrap();
    let state = state_in(&folder, true).await;
    let app = routes(state.clone());
    let chat = Uuid::new_v4();
    let tell = async |body: Value| send(&app, &[OWNER], "POST /v1/memory/outcome", body).await;
    let merged = json!({
        "session_id": chat,
        "result": "merged",
        "url": "https://example.com/team/app/pull/7",
        "commit": "abc1234",
    });
    let turn = state.runtime.session_operation(chat).await;
    let (status, answer) = tell(merged.clone()).await;
    assert_eq!((status, &answer["error"]), (409, &json!("session_busy")));
    drop(turn);
    // Nobody knows this chat, and asking again would not help.
    let nothing = json!({ "ok": true, "lessons": 0, "chat": false });
    assert_eq!(tell(merged).await, (200, nothing));
    for body in [
        json!({ "session_id": chat }),
        json!({ "session_id": chat, "result": "landed" }),
        json!({ "session_id": chat, "result": "merged", "url": "pull/7" }),
        json!({ "session_id": chat, "result": "merged", "commit": "main" }),
        json!({ "session_id": chat, "result": "merged", "branch": "main" }),
    ] {
        let (status, answer) = tell(body).await;
        assert_eq!((status, &answer["error"]), (400, &json!("invalid_request")));
    }
}
