use axum::{body::Body, http::Request, Router};
use chrono::Utc;
use http_body_util::BodyExt as _;
use ocean_core::{RoomKey, RoomParticipant, RoomParticipantKind};
use ocean_store::{RoomCloser, RoomStore as _};
use tower::ServiceExt as _;

use super::*;
use crate::tests::{
    isolated_room_fixture_state, process_env_guard_async, write_agent_fixture, TestEnvRestore,
};

const ENV: &[&str] = &[
    "OCEAN_AGENTS_DIR",
    "OCEAN_AUTH_FILE",
    "OCEAN_CODEX_AUTH_FILE",
    "OCEAN_CONFIG_DIR",
    "OCEAN_MODEL",
    "OCEAN_YOLO",
];

struct Fixture {
    state: AppState,
    app: Router,
    agents: std::path::PathBuf,
}

impl Fixture {
    fn new(tmp: &tempfile::TempDir) -> Self {
        let state = isolated_room_fixture_state(tmp);
        let agents = tmp.path().join("agents");
        std::env::set_var("OCEAN_AGENTS_DIR", &agents);
        Self {
            app: crate::room_routes().with_state(state.clone()),
            state,
            agents,
        }
    }

    /// The folder of the agent: what it asks for and what it is told.
    fn folder(&self, capabilities: &str, instructions: &str) {
        let config = format!("capabilities = [{capabilities}]");
        write_agent_fixture(&self.agents, "helper", &config, Some(instructions));
    }

    async fn call(&self, method: &str, path: &str, body: Value, operator: bool) -> (u16, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if operator {
            request = request.header("x-ocean-operator", "test-room-operator");
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// A room with the agent in it, approved to read files and answer mentions.
    async fn room(&self, name: &str) -> RoomKey {
        let key = RoomKey::new(name);
        self.state
            .rooms
            .write(|store| {
                store.create(key.clone(), name, None, Utc::now())?;
                let ann = RoomParticipant {
                    id: "ann".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Ann".into(),
                };
                store.add_participant(&key, ann, Utc::now())
            })
            .unwrap();
        let path = format!("/v1/rooms/persistent/{name}/agents");
        let (status, body) = self
            .call(
                "POST",
                &format!("{path}/bootstrap"),
                json!({"owner_member_id": "ann", "agent_package_id": "helper"}),
                true,
            )
            .await;
        assert_eq!(status, 201, "{body}");
        let (status, body) = self
            .call(
                "POST",
                &path,
                json!({
                    "agent_member_id": "helper",
                    "agent_package_id": "helper",
                    "owner_member_id": "ann",
                    "decision_id": Uuid::new_v4().to_string(),
                    "activation_policy": "mention",
                    "context_policy": "room_history",
                    "room_capability_grants": ["room_post"],
                }),
                true,
            )
            .await;
        assert_eq!(status, 201, "{body}");
        key
    }

    async fn state_in(&self, room: &str) -> Value {
        let path = format!("/v1/rooms/persistent/{room}/agents");
        let (status, list) = self.call("GET", &path, Value::Null, false).await;
        assert_eq!(status, 200, "{list}");
        let (_, one) = self
            .call("GET", &format!("{path}/helper"), Value::Null, false)
            .await;
        let state = &list["bindings"][0]["state"];
        assert_eq!(state, &one["binding"]["state"]);
        state.clone()
    }

    fn binding(&self, room: &RoomKey) -> RoomAgentBinding {
        self.state
            .rooms
            .read(|store| store.room_agent_binding(room, "helper"))
            .unwrap()
            .unwrap()
    }
}

#[tokio::test]
async fn an_agent_shows_the_state_it_is_in_now() {
    let _guard = process_env_guard_async().await;
    let _env = TestEnvRestore::capture(ENV);
    let tmp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&tmp);
    fixture.folder("\"room_post\"", "Be brief.");
    fixture.room("one").await;
    assert_eq!(fixture.state_in("one").await, "ready");

    fixture.folder("\"room_post\"", "Be long.");
    assert_eq!(fixture.state_in("one").await, "changed");

    std::fs::write(fixture.agents.join("helper/agent.toml"), "not = [toml").unwrap();
    assert_eq!(fixture.state_in("one").await, "folder_unreadable");

    std::fs::remove_dir_all(fixture.agents.join("helper")).unwrap();
    assert_eq!(fixture.state_in("one").await, "folder_missing");

    // An agent that takes no stand-in for a model nobody here knows.
    write_agent_fixture(
        &fixture.agents,
        "helper",
        "model = 'nowhere/none'\nfallback = 'none'",
        None,
    );
    let binding = fixture.binding(&RoomKey::new("one"));
    let package = resolve_package("helper").unwrap();
    fixture.state.rooms.read(|store| {
        let approved = RoomAgentBinding {
            agent_definition_digest: package.definition_digest.clone(),
            ..binding
        };
        let facts = BindingFacts::read(store, approved, true).unwrap();
        let packages = Packages::from([("helper".to_string(), Ok(package))]);
        assert_eq!(
            facts.state(&fixture.state.runtime, &packages),
            AgentState::ModelUnavailable
        );
    });
}

/// The mention an agent cannot answer leaves one line that says why.
#[tokio::test]
async fn the_first_mention_after_an_edit_says_why_nobody_answers() {
    let _guard = process_env_guard_async().await;
    let _env = TestEnvRestore::capture(ENV);
    let tmp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&tmp);
    fixture.folder("\"room_post\"", "Be brief.");
    let room = fixture.room("one").await;
    fixture.folder("\"room_post\"", "Be long.");
    for _ in 0..2 {
        let before = fixture
            .state
            .rooms
            .read(|store| store.transcript(&room, None))
            .unwrap();
        let refused = super::super::admit_room_agent(
            &fixture.state,
            &room,
            "helper",
            "helper",
            super::super::AdmissionTrigger::Mention,
        )
        .await;
        assert!(refused.is_err());
        let after = fixture
            .state
            .rooms
            .read(|store| store.transcript(&room, None))
            .unwrap();
        let new: Vec<_> = after[before.len()..]
            .iter()
            .map(|row| {
                crate::persistent_rooms::room_history_text(
                    row.body.clone(),
                    row.author_kind,
                    row.kind,
                )
            })
            .collect();
        assert_eq!(new, ["[room agent admission refused: stale] helper"]);
    }
}

#[tokio::test]
async fn a_right_that_the_request_does_not_name_keeps_its_value() {
    let _guard = process_env_guard_async().await;
    let _env = TestEnvRestore::capture(ENV);
    let tmp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&tmp);
    fixture.folder("\"room_post\", \"room_catalog\"", "Be brief.");
    let room = fixture.room("one").await;
    let path = "/v1/rooms/persistent/one/agents/helper/reauthorize";
    let decision = || Uuid::new_v4().to_string();

    let (status, body) = fixture
        .call("POST", path, json!({"decision_id": decision()}), true)
        .await;
    assert_eq!(status, 200, "{body}");
    let kept = fixture.binding(&room);
    assert_eq!(kept.generation, 2);
    assert_eq!(kept.activation_policy, ActivationPolicy::Mention);
    assert_eq!(kept.context_policy, ContextPolicy::RoomHistory);
    assert_eq!(kept.room_capability_grants, ["room_post"]);

    let none = json!({"decision_id": decision(), "room_capability_grants": []});
    let (status, _) = fixture.call("POST", path, none, true).await;
    assert_eq!(status, 200);
    let named = fixture.binding(&room);
    assert!(named.room_capability_grants.is_empty());
    assert_eq!(named.context_policy, ContextPolicy::RoomHistory);
}

/// One button for an edited agent: it shows what changed and brings the agent back
/// in every room that it stopped in, with the rights it had there.
#[tokio::test]
async fn an_edited_agent_is_renewed_in_all_its_rooms_at_once() {
    let _guard = process_env_guard_async().await;
    let _env = TestEnvRestore::capture(ENV);
    let tmp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&tmp);
    fixture.folder("\"room_post\", \"room_catalog\"", "Be brief.");
    let (one, two) = (fixture.room("one").await, fixture.room("two").await);
    let (paused, closed) = (fixture.room("paused").await, fixture.room("closed").await);
    let pause = json!({"decision_id": Uuid::new_v4().to_string()});
    let (status, _) = fixture
        .call(
            "POST",
            "/v1/rooms/persistent/paused/agents/helper/suspend",
            pause,
            true,
        )
        .await;
    assert_eq!(status, 200);
    fixture
        .state
        .rooms
        .write(|store| store.close_with_marker(&closed, RoomCloser::Member("ann"), Utc::now()))
        .unwrap();

    let path = "/v1/rooms/agents/helper/renewal";
    fixture.folder("\"room_post\", \"file_issue\"", "Be long.");
    std::fs::create_dir_all(fixture.agents.join("helper/skills")).unwrap();
    std::fs::write(fixture.agents.join("helper/skills/ship.md"), "Ship it").unwrap();
    let (status, shown) = fixture.call("GET", path, Value::Null, false).await;
    assert_eq!(status, 200, "{shown}");
    let room = |name: &str| {
        let rooms = shown["rooms"].as_array().unwrap().iter();
        rooms
            .clone()
            .find(|room| room["room_id"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(
        room("one"),
        json!({
            "room_id": "one",
            "room_name": "one",
            "agent_member_id": "helper",
            "state": "changed",
            "renewable": true,
            "changed_files": [
                {"path": "agent.toml", "change": "changed"},
                {"path": "instructions.md", "change": "changed"},
                {"path": "skills/ship.md", "change": "added"},
            ],
            "added_capabilities": ["file_issue"],
            "removed_capabilities": ["room_catalog"],
            "kept_grants": ["room_post"],
            "dropped_grants": [],
        })
    );
    assert_eq!(room("paused")["state"], "suspended");
    assert_eq!(room("closed")["state"], "room_closed");
    assert!(!shown.to_string().contains("Be long"), "names, not words");

    let digest = shown["definition_digest"].clone();
    let body = json!({
        "expected_definition_digest": digest,
        "room_ids": ["one", "two", "paused", "closed"],
    });
    let elsewhere = json!({"expected_definition_digest": digest, "room_ids": ["paused"]});
    let (_, none) = fixture.call("POST", path, elsewhere, true).await;
    assert_eq!(none["rooms"], json!([]), "only the rooms that were shown");
    let (status, _) = fixture.call("POST", path, body.clone(), false).await;
    assert_eq!(status, 503, "only the operator approves");
    let other = json!({"expected_definition_digest": "sha256:other", "room_ids": []});
    let (status, refused) = fixture.call("POST", path, other, true).await;
    assert_eq!(
        (status, &refused["error"]),
        (409, &json!("definition_digest_mismatch"))
    );

    // One room whose owner is gone does not keep the other one waiting.
    fixture
        .state
        .rooms
        .write(|store| store.remove_participant(&two, "ann", Utc::now()))
        .unwrap();
    let (status, renewed) = fixture.call("POST", path, body.clone(), true).await;
    assert_eq!(status, 200, "{renewed}");
    assert_eq!(
        renewed["rooms"],
        json!([{
            "room_id": "one",
            "room_name": "one",
            "agent_member_id": "helper",
            "renewed": true,
            "error": null,
        }])
    );
    let binding = fixture.binding(&one);
    assert_eq!(binding.status, AgentBindingStatus::Active);
    assert_eq!(binding.agent_definition_digest, digest);
    assert_eq!(binding.activation_policy, ActivationPolicy::Mention);
    assert_eq!(binding.context_policy, ContextPolicy::RoomHistory);
    assert_eq!(binding.room_capability_grants, ["room_post"]);
    assert_eq!(fixture.state_in("one").await, "ready");
    for (room, status) in [
        (&two, AgentBindingStatus::Active),
        (&paused, AgentBindingStatus::Suspended),
        (&closed, AgentBindingStatus::Suspended),
    ] {
        let binding = fixture.binding(room);
        assert_eq!(binding.status, status);
        assert_ne!(binding.agent_definition_digest, digest);
    }
    let (_, again) = fixture.call("POST", path, body, true).await;
    assert_eq!(again["rooms"], json!([]));
}

/// The right to read one repository is not a right to the one that the room names
/// today.
#[tokio::test]
async fn a_renewal_does_not_move_a_grant_to_another_repository() {
    let _guard = process_env_guard_async().await;
    let _env = TestEnvRestore::capture(ENV);
    let tmp = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&tmp);
    fixture.folder("\"room_post\", \"github_read\"", "Be brief.");
    let room = fixture.room("one").await;
    let repository = |id: u64| {
        let profile = ocean_store::PutRoomProfileInput {
            repos: vec![ocean_store::RepoRef {
                alias: "src".into(),
                remote: "https://github.com/o/n.git".into(),
                default_branch: None,
                resource_id: None,
                github_repository_id: Some(id),
                credential_slot: Some("GH".into()),
            }],
            tools: vec![],
            credential_slots: vec![ocean_store::CredentialSlot {
                name: "GH".into(),
                purpose: String::new(),
                required: false,
                resolvers: vec!["env:OCEAN_TEST_GH_TOKEN".into()],
            }],
            default_resource_id: None,
            agent_defaults: Default::default(),
            agent_mention_convening: false,
            updated_by: "operator".into(),
            decision_id: Uuid::new_v4().to_string(),
            request_digest: Uuid::new_v4().to_string(),
        };
        fixture
            .state
            .rooms
            .write(|store| store.put_room_profile(&room, profile, Utc::now()))
            .unwrap();
    };
    repository(1);
    let reauthorize = "/v1/rooms/persistent/one/agents/helper/reauthorize";
    let grant = json!({
        "decision_id": Uuid::new_v4().to_string(),
        "room_capability_grants": ["github_read", "room_post"],
    });
    let (status, body) = fixture.call("POST", reauthorize, grant, true).await;
    assert_eq!(status, 200, "{body}");

    fixture.folder("\"room_post\", \"github_read\"", "Be long.");
    let path = "/v1/rooms/agents/helper/renewal";
    let (_, same) = fixture.call("GET", path, Value::Null, false).await;
    let kept = json!(["github_read", "room_post"]);
    assert_eq!(same["rooms"][0]["kept_grants"], kept);
    let preview = || async {
        let path = Path(("one".to_string(), "helper".to_string()));
        super::super::room_agent_preview(State(fixture.state.clone()), path)
            .await
            .1
             .0
    };
    assert_eq!(preview().await["kept_grants"], kept);

    repository(2);
    let (_, other) = fixture.call("GET", path, Value::Null, false).await;
    assert_eq!(other["rooms"][0]["dropped_grants"], json!(["github_read"]));
    let shown = preview().await;
    assert_eq!(shown["kept_grants"], json!(["room_post"]));
    assert_eq!(
        shown["grantable_capabilities"], kept,
        "a person may tick it"
    );
    let body = json!({
        "expected_definition_digest": other["definition_digest"],
        "room_ids": ["one"],
    });
    let (_, renewed) = fixture.call("POST", path, body, true).await;
    assert_eq!(renewed["rooms"][0]["renewed"], true, "{renewed}");
    assert_eq!(fixture.binding(&room).room_capability_grants, ["room_post"]);
}
