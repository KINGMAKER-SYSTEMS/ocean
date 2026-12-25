//! The inspection routes through the production router.

use super::*;
use crate::{
    app_router,
    tests::{capture_sent_tools, fake_convene_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK},
    AllowedHosts, BrowserOrigins,
};
use axum::{body::Body, http::Request, Router};
use http_body_util::BodyExt;
use ocean_core::{HandoffFile, RulesFile};
use tower::ServiceExt;

struct Fixture {
    config: tempfile::TempDir,
    work: tempfile::TempDir,
    state: AppState,
    app: Router,
}

impl Fixture {
    async fn new() -> Self {
        let _lock = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
        let config = tempfile::tempdir().unwrap();
        let state = fake_convene_state(&config);
        let app = app_router(BrowserOrigins::default(), AllowedHosts::default(), true)
            .with_state(state.clone());
        Self {
            config,
            work: tempfile::tempdir().unwrap(),
            state,
            app,
        }
    }

    fn work(&self) -> String {
        self.work.path().display().to_string()
    }

    fn session(&self) -> SessionId {
        let created = self.state.runtime.create_session(&self.work(), None);
        created.unwrap().0
    }

    async fn ask(&self, id: SessionId, text: &str) {
        let runtime = &self.state.runtime;
        assert!(runtime
            .append_session_message(id, text.into())
            .await
            .unwrap());
    }

    fn session_file(&self, id: SessionId) -> PathBuf {
        let folders = std::fs::read_dir(self.config.path().join("sessions")).unwrap();
        let mut files = folders.map(|folder| folder.unwrap().path().join(format!("{id}.json")));
        files.find(|file| file.exists()).expect("the session file")
    }

    async fn get(&self, uri: impl std::fmt::Display) -> (StatusCode, Value) {
        self.send(Request::get(uri.to_string()).body(Body::empty()))
            .await
    }

    async fn hand_over(&self, id: SessionId, body: &str) -> (StatusCode, Value) {
        let request = Request::post(format!("/v1/sessions/{id}/handoff"))
            .header("content-type", "application/json");
        self.send(request.body(Body::from(body.to_string()))).await
    }

    async fn send(&self, request: axum::http::Result<Request<Body>>) -> (StatusCode, Value) {
        let response = self.app.clone().oneshot(request.unwrap()).await.unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap())
    }
}

fn refused(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}

#[tokio::test]
async fn a_handover_is_written_and_found_again() {
    let fixture = Fixture::new().await;
    let id = fixture.session();
    let newest = format!("/v1/agent/handoff?cwd={}", fixture.work());
    assert_eq!(
        fixture.get(&newest).await,
        (StatusCode::OK, json!({ "ok": true, "handoff": null }))
    );
    assert_eq!(
        fixture.hand_over(id, "{}").await,
        (
            StatusCode::CONFLICT,
            refused("there is nothing to hand over yet")
        )
    );

    fixture.ask(id, "fix the retry").await;
    let (status, body) = fixture
        .hand_over(id, r#"{"note":"start with a test"}"#)
        .await;
    assert_eq!(
        (status, &body["ok"]),
        (StatusCode::OK, &json!(true)),
        "{body}"
    );
    let written: HandoffFile = serde_json::from_value(body["handoff"].clone()).unwrap();
    let text = std::fs::read_to_string(&written.path).unwrap();
    assert!(text.contains("## Next\n\nstart with a test\n"), "{text}");
    assert!(text.contains("> fix the retry\n"), "{text}");
    // The folder is no repository, and the file says what that costs.
    assert!(text.contains("Git could not compare this folder"), "{text}");

    let (_, found) = fixture.get(&newest).await;
    assert_eq!(found["handoff"]["path"], json!(written.path));
    let elsewhere = tempfile::tempdir().unwrap();
    let (_, none) = fixture
        .get(format!(
            "/v1/agent/handoff?cwd={}",
            elsewhere.path().display()
        ))
        .await;
    assert_eq!(none["handoff"], Value::Null);

    let (status, body) = fixture.hand_over(id, "not json").await;
    assert_eq!(
        (status, body),
        (StatusCode::BAD_REQUEST, refused("invalid_request"))
    );
}

#[tokio::test]
async fn a_room_session_is_not_handed_over() {
    let fixture = Fixture::new().await;
    let id = fixture.session();
    fixture.ask(id, "said in a room").await;
    let file = fixture.session_file(id);
    let mut stored: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    stored["room_session"] = json!(true);
    std::fs::write(&file, stored.to_string()).unwrap();
    assert_eq!(
        fixture.hand_over(id, "{}").await,
        (
            StatusCode::FORBIDDEN,
            refused("a room session cannot be handed over")
        )
    );
    assert!(!fixture.work.path().join(".ocean").exists());
}

#[tokio::test]
async fn an_unknown_session_and_an_unreadable_one_are_told_apart() {
    let fixture = Fixture::new().await;
    let unknown = SessionId::new_v4();
    let missing = (StatusCode::NOT_FOUND, refused("session not found"));
    let diff = |id| format!("/v1/sessions/{id}/diff");
    assert_eq!(fixture.get(diff(unknown)).await, missing);
    assert_eq!(fixture.hand_over(unknown, "{}").await, missing);

    let broken = fixture.session();
    let (status, body) = fixture.get(diff(broken)).await;
    assert_eq!(
        (status, &body["diff"]["files"]),
        (StatusCode::OK, &json!([]))
    );
    std::fs::write(fixture.session_file(broken), "{ not a session").unwrap();
    // The fixed text names no path of the user's.
    let unreadable = (
        StatusCode::INTERNAL_SERVER_ERROR,
        refused("session could not be read"),
    );
    assert_eq!(fixture.get(diff(broken)).await, unreadable);
    assert_eq!(fixture.hand_over(broken, "{}").await, unreadable);
}

#[tokio::test]
async fn the_rules_of_a_folder_are_listed_without_a_session() {
    let fixture = Fixture::new().await;
    let rules = format!("/v1/agent/rules?cwd={}&client_type=tui", fixture.work());
    std::fs::write(fixture.work.path().join("AGENTS.md"), "Be brief.\n").unwrap();
    let (status, body) = fixture.get(&rules).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let files: Vec<RulesFile> = serde_json::from_value(body["files"].clone()).unwrap();
    assert!(files[0].path.ends_with("/AGENTS.md"), "{files:?}");
    assert_eq!((files[0].bytes, &files[0].problem), (10, &None));
    assert!(
        !body.to_string().contains("Be brief"),
        "sizes, not contents"
    );

    let gone = fixture.work.path().join("gone");
    let (status, body) = fixture
        .get(format!("/v1/agent/rules?cwd={}", gone.display()))
        .await;
    assert_eq!(
        (status, &body["ok"]),
        (StatusCode::BAD_REQUEST, &json!(false))
    );
}

#[tokio::test]
async fn only_the_owner_trusts_the_skills_of_a_project() {
    let fixture = Fixture::new().await;
    let work = fixture.work.path().canonicalize().unwrap();
    let skill = work.join(".claude/skills/zorp/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(&skill, "---\nname: zorp\n---\nPrivate text\n").unwrap();
    let rules = format!("/v1/agent/rules?cwd={}", fixture.work());
    let (_, body) = fixture.get(&rules).await;
    let root = work.display().to_string();
    let offered = json!({"root": root, "count": 1, "sources": ["claude"]});
    assert_eq!(body["untrusted_skills"], offered);

    let trust = async |headers: &[(&str, &str)], body: Value| {
        let mut request =
            Request::post("/v1/agent/rules/trust").header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        fixture
            .send(request.body(Body::from(body.to_string())))
            .await
            .0
    };
    let owner = ("x-ocean-operator", "test-room-operator");
    let yes = json!({"root": root, "sources": ["claude"]});
    let settings = fixture.config.path().join("ocean.toml");
    for (headers, body, expected) in [
        (vec![], yes.clone(), StatusCode::SERVICE_UNAVAILABLE),
        (
            vec![("x-ocean-operator", "wrong")],
            yes.clone(),
            StatusCode::FORBIDDEN,
        ),
        (
            vec![owner, ("cookie", "a=b")],
            yes.clone(),
            StatusCode::FORBIDDEN,
        ),
        (vec![owner], offered, StatusCode::BAD_REQUEST),
        (
            vec![owner],
            json!({"root": "/no/such", "sources": ["claude"]}),
            StatusCode::CONFLICT,
        ),
    ] {
        assert_eq!(trust(&headers, body).await, expected, "{headers:?}");
        assert!(!settings.exists());
    }

    assert_eq!(trust(&[owner], yes).await, StatusCode::OK);
    let (_, body) = fixture.get(&rules).await;
    assert_eq!(body["untrusted_skills"], Value::Null);
}

/// Each way to start a turn tells the agent of the skill its prompt names, and
/// none does with the switch off.
#[tokio::test]
async fn every_turn_route_gives_skill_hints() {
    let _lock = AUTO_CONVENE_ENV_LOCK.lock().await;
    let names = [
        "OCEAN_CONFIG_DIR",
        "OCEAN_LONGHOUSE_MODE",
        "OCEAN_LONGHOUSE_PREPARE",
        "OCEAN_MODEL",
        "OCEAN_YOLO",
    ];
    let _restore = TestEnvRestore::capture(&names);
    std::env::remove_var("OCEAN_LONGHOUSE_MODE");
    let config = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let work = work.path().canonicalize().unwrap();
    std::fs::create_dir_all(work.join("skills/zorp")).unwrap();
    std::fs::write(work.join("skills/zorp/SKILL.md"), "# Zorp\n").unwrap();
    let mut state = fake_convene_state(&config);
    capture_sent_tools(&mut state);
    let model = ocean_runtime::FAKE_TOOL_MODEL;
    state.runtime.set_model(model).unwrap();
    let codex = [ProjectSource::Codex];
    skills::trust(state.runtime.config_dir(), &work, &codex).unwrap();
    let app = app_router(BrowserOrigins::default(), AllowedHosts::default(), true)
        .with_state(state.clone());

    for (switch, hints) in [("1", 1), ("0", 0)] {
        std::env::set_var("OCEAN_LONGHOUSE_PREPARE", switch);
        for route in ["/v1/prompt", "/v1/requests", "/v1/agent/turns"] {
            let id = state
                .runtime
                .create_session(&work.display().to_string(), None);
            let id = id.unwrap().0;
            let body = json!({"prompt": "use zorp", "session_id": id, "cwd": work});
            let request = Request::post(route)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert!(response.status().is_success(), "{route}");
            let answer = response.into_body().collect().await.unwrap().to_bytes();
            let answer = String::from_utf8_lossy(&answer);
            assert!(answer.contains("\"ok\":true"), "{route}: {answer}");
            // The turn holds its session until it has ended.
            let limit = std::time::Duration::from_secs(60);
            let ended = tokio::time::timeout(limit, state.runtime.session_operation(id));
            drop(ended.await.expect("the turn ends"));
            let folders = std::fs::read_dir(config.path().join("sessions")).unwrap();
            let mut files = folders.map(|one| one.unwrap().path().join(format!("{id}.json")));
            let saved = files.find(|file| file.exists()).expect("the session file");
            let saved = std::fs::read_to_string(saved).unwrap();
            assert_eq!(saved.matches("- skill://zorp").count(), hints, "{route}");
        }
    }
}
