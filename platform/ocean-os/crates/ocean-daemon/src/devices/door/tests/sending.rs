//! What a device may do beyond reading: answer, and send if it is allowed to.

use ocean_core::{
    OceanEvent, PermissionMode, PermissionStatus, RequestState, RoomKey, RoomParticipant,
    RoomParticipantKind,
};
use ocean_runtime::PermissionDecision;
use ocean_store::RoomStore as _;

use super::*;
use crate::{
    jobs::Place,
    request_control::register_running_request,
    scripted_model::{with_model, Script, PROMPT},
    session_messages::{Owed, SessionMessages},
    tests::{
        authorize_room_agent_fixture, canonical_test_workspace, process_env_guard_async,
        write_agent_fixture, TestEnvRestore,
    },
    turn_continuation::take_up,
};

/// The secret of the turns that start on this computer.
const SECRET: &str = "a-secret-of-one-turn";

const TURNS: &str = "POST /v1/agent/turns";

/// An Ocean with an open door that asks before it runs a tool.
struct Fixture {
    ocean: Ocean,
    model: Arc<Script>,
    _env: TestEnvRestore,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

/// Keep the messages in a file, as Ocean does, and see what an earlier one left.
async fn open_messages(state: &mut AppState, folder: &Path, jobs: Option<Place>) -> Owed {
    let (file, shutdown) = (folder.join("messages.db"), state.shutdown.clone());
    let opened = SessionMessages::open(&file, &state.runtime, jobs, shutdown).await;
    let (messages, owed) = opened.unwrap();
    state.session_messages = messages;
    owed
}

impl Fixture {
    async fn new(script: &[(&'static str, Value)]) -> Self {
        Self::with_jobs(script, None).await
    }

    async fn with_jobs(script: &[(&'static str, Value)], jobs: Option<Place>) -> Self {
        let guard = process_env_guard_async().await;
        let env = TestEnvRestore::capture(&[
            "OCEAN_AGENTS_DIR",
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_LONGHOUSE_PREPARE",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
        ]);
        let mut ocean = Ocean::new();
        let model = with_model(&mut ocean.state, script);
        let folder = ocean.folder.path();
        open_messages(&mut ocean.state, folder, jobs).await;
        std::env::set_var("OCEAN_AUTH_FILE", folder.join("auth.json"));
        std::env::set_var("OCEAN_CODEX_AUTH_FILE", folder.join("codex-auth.json"));
        std::env::set_var("OCEAN_LONGHOUSE_PREPARE", "0");
        std::env::set_var("OCEAN_AGENTS_DIR", folder.join("agents"));
        assert_eq!(ocean.access(true).await.0, StatusCode::OK);
        let fixture = Self {
            ocean,
            model,
            _env: env,
            _guard: guard,
        };
        fixture.let_agent("yolo = false");
        fixture
    }

    /// Write the settings of the agent that every turn here runs as. The
    /// computer allows everything, so without `yolo = false` nothing asks.
    fn let_agent(&self, settings: &str) {
        let agents = self.ocean.folder.path().join("agents");
        write_agent_fixture(&agents, "careful", settings, None);
    }

    /// The next Ocean on the same files, once this device was removed. The turns
    /// of this one stop where they are, as in a crash.
    async fn restart(&mut self, script: &[(&'static str, Value)], removed: Option<&str>) -> Owed {
        let folder = self.ocean.folder.path();
        let (mut state, _) = daemon(&self.ocean.folder);
        with_model(&mut state, script);
        if let Some(device) = removed {
            state.devices.remove(device).unwrap();
        }
        assert!(state.runtime.interrupt_unfinished_turns().is_empty());
        let owed = open_messages(&mut state, folder, None).await;
        self.ocean.state.door.close().await;
        state.door = self.ocean.door();
        state.door.reopen(&state).await;
        self.ocean.state = state;
        owed
    }

    fn workspace(&self) -> String {
        canonical_test_workspace(self.ocean.folder.path())
    }

    /// A turn with an id of its own.
    fn message(&self, on_restart: Option<&str>) -> Value {
        json!({
            "message_id": Uuid::new_v4(),
            "on_restart": on_restart,
            "prompt": PROMPT,
            "cwd": self.workspace(),
            "agent": "careful",
        })
    }

    /// What the owner sees of a message, once it is no longer `seen`.
    async fn message_after(&self, id: &Value, seen: &Value) -> Value {
        let mut route = format!("GET /v1/messages/{}", id.as_str().unwrap());
        if let Some(rev) = seen["rev"].as_str() {
            route += &format!("?after={rev}&wait=15");
        }
        let (status, message) = self.ocean.owner(&route, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{message}");
        message
    }

    /// The message once its turn has ended.
    async fn ended_message(&self, id: &Value) -> Value {
        let mut message = self.message_after(id, &Value::Null).await;
        while message["state"] == "running" {
            let changed = self.message_after(id, &message).await;
            assert_ne!(changed["rev"], message["rev"], "{message}");
            message = changed;
        }
        message
    }

    fn turn(&self) -> Value {
        json!({
            "prompt": PROMPT,
            "cwd": self.workspace(),
            "agent": "careful",
            "decision_token": SECRET,
        })
    }

    /// Start a turn on this computer.
    async fn start(&self) -> Value {
        let (status, turn) = self.ocean.owner(TURNS, self.turn()).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{turn}");
        turn
    }

    /// Ask for something as the device with this secret.
    async fn device(&self, secret: &str, route: &str, body: Value) -> (StatusCode, Value) {
        let answer = self.ocean.send(route, self.ocean.headers(secret), body);
        let answer = answer.await;
        let status = answer.status();
        let body = answer.bytes().await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn answers(&self, secret: &str, question: &PermissionStatus, body: Value) -> StatusCode {
        let (route, body) = decision(question, body);
        self.device(secret, &route, body).await.0
    }

    /// The question that waits in this turn.
    async fn question(&self, turn: &Value) -> PermissionStatus {
        let permissions = &self.ocean.state.permissions;
        let asked = async {
            loop {
                for waiter in permissions.read().await.values() {
                    if json!(waiter.status.request_id) == turn["turn_id"] {
                        return waiter.status.clone();
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(SOON * 4, asked).await.expect("a question")
    }

    async fn ended(&self, turn: &Value) {
        let session = serde_json::from_value(turn["session_id"].clone()).unwrap();
        // The turn holds its session until it has ended.
        let ended = self.ocean.state.runtime.session_operation(session);
        drop(timeout(SOON * 4, ended).await.expect("the turn ends"));
    }

    async fn state_of(&self, turn: &Value) -> RequestState {
        let id = serde_json::from_value(turn["turn_id"].clone()).unwrap();
        self.ocean.state.requests.read().await[&id].status.state
    }

    async fn stops(&self, turn: &Value) {
        let stopped = async {
            while self.state_of(turn).await != RequestState::Cancelled {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(SOON, stopped).await.expect("the turn is cancelled");
    }
}

/// A call that writes this file.
fn write(path: &Path, name: &str) -> (&'static str, Value) {
    let path = path.join(name);
    ("write", json!({ "path": path, "content": "ok" }))
}

fn decision(question: &PermissionStatus, mut body: Value) -> (String, Value) {
    body["permission_id"] = json!(question.permission_id);
    let id = question.permission_id;
    (format!("POST /v1/permissions/{id}/decision"), body)
}

/// What the screens hear of the answers, in order.
fn told(events: &mut tokio::sync::broadcast::Receiver<ocean_core::EventEnvelope>) -> Vec<String> {
    let mut told = Vec::new();
    while let Ok(envelope) = events.try_recv() {
        if let OceanEvent::PermissionDecision {
            allowed,
            reason,
            device,
        } = envelope.event
        {
            let (reason, device) = (reason.as_deref(), device.as_deref());
            told.push(ocean_core::permission_answer(allowed, reason, device));
        }
    }
    told
}

// ── Answering ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_device_answers_for_work_that_started_on_the_computer() {
    let work = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&[write(work.path(), "a"), write(work.path(), "b")]).await;
    let (_, phone) = join(&fixture.ocean.state.devices, "Ana's phone", false);
    let mut events = fixture.ocean.state.events.subscribe();
    let turn = fixture.start().await;
    let first = fixture.question(&turn).await;

    // A program on this computer still needs the secret of the turn.
    let (route, body) = decision(&first, json!({ "decision": "allow" }));
    let (status, _) = fixture.ocean.owner(&route, body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let allow = json!({ "decision": "allow" });
    let status = fixture.answers(&phone, &first, allow.clone()).await;
    assert_eq!(status, StatusCode::OK);
    // The first answer counts, and it covers one call.
    let status = fixture.answers(&phone, &first, allow).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let second = fixture.question(&turn).await;
    assert_ne!(second.permission_id, first.permission_id);
    // An agent reads the reason, and this device may not send.
    let deny = json!({ "decision": "deny", "reason": "Run my command instead." });
    assert_eq!(fixture.answers(&phone, &second, deny).await, StatusCode::OK);
    fixture.ended(&turn).await;
    assert!(work.path().join("a").exists() && !work.path().join("b").exists());
    assert_eq!(
        told(&mut events),
        ["allowed from Ana's phone", "denied from Ana's phone"]
    );
    let session = serde_json::from_value(turn["session_id"].clone()).unwrap();
    let session = fixture.ocean.state.runtime.session_detail(session).unwrap();
    let heard = serde_json::to_string(&session).unwrap();
    assert!(heard.contains("permission denied by operator"));
    assert!(!heard.contains("Run my command"), "{heard}");
}

#[tokio::test]
async fn always_allow_covers_one_tool_in_one_run_while_the_device_is_connected() {
    let bash = ("bash", json!({ "command": "true" }));
    for removed in [false, true] {
        let work = tempfile::tempdir().unwrap();
        let write = |name| write(work.path(), name);
        let script = [write("a"), write("b"), bash.clone(), write("a")];
        let fixture = Fixture::new(&script).await;
        let devices = &fixture.ocean.state.devices;
        let (device, phone) = join(devices, "Ana's phone", false);
        let mut events = fixture.ocean.state.events.subscribe();
        let turn = fixture.start().await;
        let first = fixture.question(&turn).await;
        assert_eq!(first.tool, "write");
        assert!(first.can_always_allow);
        let always = json!({ "decision": "allow_session" });
        let status = fixture.answers(&phone, &first, always).await;
        assert_eq!(status, StatusCode::OK);

        // The second write asks nobody. Another tool does.
        let other = fixture.question(&turn).await;
        assert_eq!(other.tool, "bash");
        assert!(work.path().join("b").exists());
        std::fs::remove_file(work.path().join("a")).unwrap();
        if removed {
            devices.remove(&device.id).unwrap();
        }
        let (route, body) = decision(
            &other,
            json!({ "decision": "allow", "decision_token": SECRET }),
        );
        assert_eq!(fixture.ocean.owner(&route, body).await.0, StatusCode::OK);
        if removed {
            let again = fixture.question(&turn).await;
            // The same call as the first one, but not the same question: a screen
            // that shows the first as answered would not show it again.
            assert_eq!((&again.tool, &again.args), (&first.tool, &first.args));
            assert_ne!(again.permission_id, first.permission_id);
            let (route, body) = decision(
                &again,
                json!({ "decision": "allow_session", "decision_token": SECRET }),
            );
            assert_eq!(fixture.ocean.owner(&route, body).await.0, StatusCode::OK);
        }
        fixture.ended(&turn).await;
        assert!(work.path().join("a").exists());
        let mut expected = vec!["always allowed from Ana's phone", "allowed"];
        expected.extend(removed.then_some("always allowed"));
        assert_eq!(told(&mut events), expected);

        // A helper is a run of its own as well.
        let next = fixture.start().await;
        assert_eq!(fixture.question(&next).await.tool, "write");
    }
}

/// Ask through a policy of the daemon, in a request that is registered.
async fn policy(
    state: &AppState,
    mode: PermissionMode,
) -> (Arc<dyn ocean_runtime::PermissionPolicy>, Uuid) {
    let mut request = ocean_core::PromptRequest {
        prompt: PROMPT.into(),
        images: None,
        request_id: None,
        session_id: None,
        create_if_missing: true,
        max_turns: None,
        yolo: false,
        cwd: String::new(),
        project_id: None,
        client_type: None,
        decision_token: Some(SECRET.into()),
    };
    let running = RequestState::Running;
    let (id, cancel) =
        register_running_request(&state.requests, &mut request, "test", running).await;
    let secret = Some(SECRET.to_string());
    let control = crate::build_prompt_control(state, id, None, mode, cancel, secret);
    (control.permission, id)
}

#[tokio::test]
async fn some_calls_are_allowed_one_at_a_time_also_by_a_device() {
    let ocean = Ocean::open().await;
    let (_, phone) = join(&ocean.state.devices, "Ana's phone", true);
    let answer = async |mut body: Value| {
        let question = loop {
            if let Some(waiter) = ocean.state.permissions.read().await.values().next() {
                break waiter.status.clone();
            }
            yield_now().await;
        };
        body["permission_id"] = json!(question.permission_id);
        let (route, body) = decision(&question, body);
        let answer = ocean.send(&route, ocean.headers(&phone), body).await;
        (answer.status(), question)
    };

    // A call that needs a person.
    let (policy, _) = policy(&ocean.state, PermissionMode::Automatic).await;
    let args = json!({ "number": 7 });
    let asked = policy.clone();
    let check = tokio::spawn(async move { asked.check_explicit("land_pr", &args).await });
    for body in [
        json!({ "decision": "allow" }),
        json!({ "decision": "allow_session" }),
        json!({ "decision": "allow_session", "by_person": true }),
    ] {
        assert_eq!(answer(body).await.0, StatusCode::CONFLICT);
        assert!(!check.is_finished());
    }
    let person = json!({ "decision": "allow", "by_person": true });
    assert_eq!(answer(person.clone()).await.0, StatusCode::OK);
    assert_eq!(check.await.unwrap(), PermissionDecision::Allow);

    // "Always allow" for the tool does not reach such a call of it.
    let always = json!({ "decision": "allow_session" });
    let (allowed, (status, _)) = tokio::join!(
        policy.check("land_pr", &Value::Null),
        answer(always.clone())
    );
    assert_eq!(
        (allowed, status),
        (PermissionDecision::Allow, StatusCode::OK)
    );
    let (allowed, (_, question)) = tokio::join!(
        policy.check_explicit("land_pr", &Value::Null),
        answer(person)
    );
    assert_eq!(allowed, PermissionDecision::Allow);
    assert!(question.person_required);

    // For one kind of a tool's calls it does not reach another kind.
    for asked in ["lsp start gopls", "lsp rename"] {
        let (allowed, (_, question)) =
            tokio::join!(policy.check(asked, &Value::Null), answer(always.clone()));
        assert_eq!(allowed, PermissionDecision::Allow);
        assert_eq!(question.tool, asked);
        let again = policy.check(asked, &Value::Null).await;
        assert_eq!(again, PermissionDecision::Allow);
    }

    // Every launch of a native CLI, and everything in manual mode.
    let (manual, _) = self::policy(&ocean.state, PermissionMode::Manual).await;
    for (policy, tool) in [(&policy, "native_cli"), (&manual, "write")] {
        for launch in 0..2 {
            let args = json!({ "launch_id": launch });
            let mut events = ocean.state.events.subscribe();
            let (allowed, (status, question)) =
                tokio::join!(policy.check(tool, &args), answer(always.clone()));
            assert_eq!(
                (allowed, status),
                (PermissionDecision::Allow, StatusCode::OK)
            );
            assert_eq!((question.tool.as_str(), &question.args), (tool, &args));
            assert!(!question.can_always_allow);
            assert_eq!(told(&mut events), ["allowed from Ana's phone"]);
        }
    }
}

#[tokio::test]
async fn a_device_answers_a_room_agent_and_never_the_owner_routes() {
    let fixture = Fixture::new(&[]).await;
    let ocean = &fixture.ocean;
    let state = &ocean.state;
    let agents = ocean.folder.path().join("agents");
    let serve = "[[subprocess_capability]]\ncommand = './serve --token=KEY'";
    write_agent_fixture(&agents, "helper", serve, None);
    let room = RoomKey::new("studio");
    let member = |id: &str, kind| RoomParticipant {
        id: id.into(),
        kind,
        display_name: id.into(),
    };
    let now = chrono::Utc::now;
    state
        .rooms
        .write(|store| {
            store.create(room.clone(), "Studio", None, now())?;
            store.add_participant(&room, member("john", RoomParticipantKind::Human), now())?;
            let helper = member("helper", RoomParticipantKind::Agent);
            store.add_agent_participant_with_owner(&room, helper, "john", now())
        })
        .unwrap();
    authorize_room_agent_fixture(
        state,
        &room,
        "helper",
        ocean_store::ActivationPolicy::Mention,
        ocean_store::ContextPolicy::RoomRecent,
    );
    let (admission, _permit) = crate::room_agent_authority::admit_room_agent(
        state,
        &room,
        "helper",
        "helper",
        crate::room_agent_authority::AdmissionTrigger::Mention,
    )
    .await
    .unwrap();
    let session = ocean_agent_sdk::AgentSessionId::new_v4();
    let run = crate::room_agent_runs::RunTracker::start(
        state.clone(),
        room.clone(),
        "helper",
        session,
        Uuid::new_v4(),
        Some(1),
        Some(1),
        "/repo".into(),
    )
    .unwrap();
    let run_id = run.run_id().to_string();
    let waiting = || {
        let run = state.rooms.read(|store| store.room_agent_run(&run_id));
        run.unwrap().unwrap().pending_permission
    };
    let secret = run.mint_decision_token();
    let (_, id) = policy(state, PermissionMode::Automatic).await;
    let cancel = CancellationToken::new();
    let control = crate::build_room_prompt_control(
        state,
        id,
        None,
        PermissionMode::Automatic,
        cancel.clone(),
        secret,
        crate::room_agent_runs::permission_wait_hook(Arc::new(Mutex::new(run))),
    );
    let control =
        crate::room_agent_authority::attach_operation_authority(control, state, &admission, cancel);
    let ask = |tool: &'static str| {
        let policy = control.permission.clone();
        tokio::spawn(async move {
            assert!(policy.should_check(tool, &json!({}), true));
            policy.check(tool, &json!({})).await
        })
    };
    let (_, phone) = join(&state.devices, "Ana's phone", false);

    let check = ask("write");
    let question = fixture.question(&json!({ "turn_id": id })).await;
    // The list of what waits leads to the room, not to the agent's own chat.
    assert_eq!(question.room.as_deref(), Some("studio"));
    while waiting().is_none() {
        yield_now().await;
    }
    // The owner's routes are closed, whatever key the device sends along.
    let mut headers = ocean.headers(&phone);
    headers.insert(OPERATOR_HEADER, HeaderValue::from_static(OWNER.1));
    for route in [
        format!("POST /v1/rooms/persistent/studio/runs/{run_id}/permission"),
        "PUT /v1/rooms/persistent/studio/agents/helper/settings".into(),
        "PUT /v1/me".into(),
    ] {
        let answer = ocean.ask(&route, headers.clone()).await;
        let code = "not_allowed_from_device";
        refused(answer, StatusCode::FORBIDDEN, code, &route);
    }
    let always = json!({ "decision": "allow_session" });
    assert_eq!(
        fixture.answers(&phone, &question, always).await,
        StatusCode::OK
    );
    assert_eq!(check.await.unwrap(), PermissionDecision::Allow);
    assert_eq!(waiting(), None);

    // The next write asks nobody, another tool does.
    assert_eq!(ask("write").await.unwrap(), PermissionDecision::Allow);
    let check = ask("bash");
    let question = fixture.question(&json!({ "turn_id": id })).await;
    let deny = json!({ "decision": "deny" });
    let status = fixture.answers(&phone, &question, deny).await;
    assert_eq!((question.tool.as_str(), status), ("bash", StatusCode::OK));
    assert!(matches!(
        check.await.unwrap(),
        PermissionDecision::Deny { .. }
    ));

    // Nor can a device that may send speak as an agent: that needs the owner key.
    let (_, tablet) = join(&state.devices, "Ana's tablet", true);
    let mut headers = ocean.headers(&tablet);
    headers.insert(OPERATOR_HEADER, HeaderValue::from_static(OWNER.1));
    let message = json!({ "author_id": "helper", "author_kind": "agent", "body": "hi" });
    let route = "POST /v1/rooms/persistent/studio/messages";
    let answer = ocean.send(route, headers, message).await;
    assert_eq!(answer.status(), StatusCode::FORBIDDEN);

    // What a device reads about the agent has no argument of its programs.
    let route = "GET /v1/rooms/persistent/studio/agents";
    let (status, agents) = ocean.ask(route, ocean.headers(&phone)).await;
    assert_eq!(status, StatusCode::OK);
    let agents = agents.to_string();
    assert!(agents.contains("subprocess:serve"), "{agents}");
    assert!(!agents.contains("KEY"), "{agents}");

    // An agent that lost its authority is refused, always allowed or not.
    state
        .rooms
        .write(|store| {
            let suspended = ocean_store::SetAgentBindingStatusInput {
                status: ocean_store::AgentBindingStatus::Suspended,
                actor: "operator:fixture".into(),
                decision_id: "suspend".into(),
                request_digest: "sha256:suspend".into(),
            };
            store.set_room_agent_binding_status(&room, "helper", suspended, now())
        })
        .unwrap();
    assert_eq!(
        ask("write").await.unwrap(),
        PermissionDecision::Deny {
            reason: "room_request_authority_changed".into()
        }
    );
}

// ── Sending ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_device_without_the_right_starts_nothing_and_says_nothing() {
    let ocean = Ocean::open().await;
    let (_, phone) = join(&ocean.state.devices, "Ana's phone", false);
    for rule in SEND {
        let route = rule.replace(['{', '}'], "");
        let answer = ocean.ask(&route, ocean.headers(&phone)).await;
        refused(answer, StatusCode::FORBIDDEN, "device_may_not_send", rule);
    }
    assert!(ocean.state.runtime.list_sessions(None).unwrap().is_empty());
}

#[tokio::test]
async fn what_a_device_sends_comes_from_the_web_app_whatever_it_says() {
    let fixture = Fixture::new(&[]).await;
    let (_, phone) = join(&fixture.ocean.state.devices, "Ana's phone", true);
    let mut turn = fixture.turn();
    turn["client_type"] = json!("factory");
    turn["message_id"] = json!(Uuid::new_v4());
    let route = TURNS;
    let (status, sent) = fixture.device(&phone, route, turn.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{sent}");
    fixture.ended(&sent).await;
    // The id is checked against what the device sent, not what became of it.
    let (status, again) = fixture.device(&phone, route, turn.clone()).await;
    assert_eq!((status, &again["repeated"]), (StatusCode::OK, &json!(true)));
    turn["prompt"] = json!("another");
    let (status, _) = fixture.device(&phone, route, turn).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let workspace = canonical_test_workspace(fixture.ocean.folder.path());
    let chat = json!({ "workspace_root": workspace, "client_type": "factory" });
    let route = "POST /v1/agent/sessions";
    let (status, created) = fixture.device(&phone, route, chat).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    for session in [&sent["session_id"], &created["session_id"]] {
        let session = serde_json::from_value(session.clone()).unwrap();
        let session = fixture.ocean.state.runtime.session_detail(session).unwrap();
        assert_eq!(session.client_type.as_deref(), Some("surface-web"));
    }
}

#[tokio::test]
async fn a_device_gets_a_turn_slot_that_programs_have_to_leave() {
    let fixture = Fixture::new(&[]).await;
    let (_, phone) = join(&fixture.ocean.state.devices, "Ana's phone", true);
    let slots = &fixture.ocean.state.turn_limiter;
    let _programs: Vec<_> = std::iter::from_fn(|| slots.try_acquire_for(false).ok()).collect();
    // A program on this computer gets none, even with the owner's key.
    let (status, _) = fixture.ocean.owner(TURNS, fixture.turn()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let (status, turn) = fixture.device(&phone, TURNS, fixture.turn()).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{turn}");
    fixture.ended(&turn).await;
}

#[tokio::test]
async fn removing_a_device_stops_its_turns_and_nobody_elses() {
    for message in [None, Some(Uuid::new_v4().to_string())] {
        let work = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(&[write(work.path(), "a")]).await;
        let devices = &fixture.ocean.state.devices;
        let (device, phone) = join(devices, "Ana's phone", true);
        let (_, tablet) = join(devices, "Ana's tablet", true);
        let route = TURNS;
        let own = fixture.start().await;
        let mut turn = fixture.turn();
        turn["message_id"] = json!(message);
        let (_, sent) = fixture.device(&phone, route, turn).await;
        let (_, other) = fixture.device(&tablet, route, fixture.turn()).await;
        for turn in [&own, &sent, &other] {
            fixture.question(turn).await;
        }
        // The chat that the phone writes in also waits for work of its own, and
        // another one works on what the phone's message sent.
        let table = rusqlite::Connection::open(fixture.ocean.folder.path().join("messages.db"));
        let table = table.unwrap();
        let waits = |session: &str, parent: Option<&String>| {
            let id = Uuid::new_v4().to_string();
            let row = "INSERT INTO session_messages (id, origin, turn_id, body_hash,
                from_label, to_session, parent_id, state, created_ms)
                VALUES (?1, ?1, ?1, '', 'tui', ?2, ?3, 'waiting', 1)";
            table.execute(row, (&id, session, parent)).unwrap();
            id
        };
        let task = waits(sent["session_id"].as_str().unwrap(), None);
        let beneath = waits(&Uuid::new_v4().to_string(), message.as_ref());

        let remove = format!("DELETE /v1/devices/{}", device.id);
        let (status, _) = fixture.ocean.owner(&remove, json!({})).await;
        assert_eq!(status, StatusCode::OK);
        fixture.stops(&sent).await;
        let ended = message.as_ref().map_or("waiting", |_| "cancelled");
        for (id, state) in [(task, "waiting"), (beneath, ended)] {
            let seen = fixture.message_after(&json!(id), &Value::Null).await;
            assert_eq!(seen["state"], state, "{seen}");
        }
        let route = "DELETE /v1/devices/self";
        assert_eq!(fixture.device(&tablet, route, json!({})).await.0, 200);
        fixture.stops(&other).await;
        fixture.question(&own).await;
        assert!(!work.path().join("a").exists());
    }
}

/// Both run as the web app, and the owner can go on in the browser with a chat from the
/// phone. The tools come first in what a provider caches, so they must be the same.
#[cfg(unix)]
#[tokio::test]
async fn the_commands_of_a_device_are_jobs_like_the_owners_and_end_with_it() {
    use crate::jobs::{
        end_with_devices,
        tests::{stop_all, this_program},
    };
    struct StopAll(TempDir);
    impl Drop for StopAll {
        fn drop(&mut self) {
            stop_all(self.0.path());
        }
    }
    let commands = StopAll(tempfile::tempdir().unwrap());
    let place = Place {
        root: commands.0.path().into(),
        runner: this_program(),
    };
    let command = json!({ "command": "sleep 60", "background": true });
    let fixture = Fixture::with_jobs(&[("bash", command)], Some(place)).await;
    fixture.let_agent("");
    let state = &fixture.ocean.state;
    let (phone, phones) = join(&state.devices, "Ana's phone", true);
    let (tablet, tablets) = join(&state.devices, "Ana's tablet", true);
    for secret in [&phones, &tablets] {
        let (status, sent) = fixture.device(secret, TURNS, fixture.turn()).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{sent}");
        fixture.ended(&sent).await;
    }
    let mut turn = fixture.turn();
    turn["client_type"] = json!("surface-web");
    let (_, own) = fixture.ocean.owner(TURNS, turn).await;
    fixture.ended(&own).await;
    {
        let offered = fixture.model.offered.lock().unwrap();
        // Ocean asks for titles too, without tools.
        let offered: Vec<_> = offered
            .iter()
            .filter(|tools| **tools != json!([]))
            .collect();
        assert_eq!(offered.len(), 6);
        assert!(offered.iter().all(|tools| *tools == offered[0]));
        assert!(offered[0].to_string().contains("\"background\""));
    }

    let until = |expected: [&'static str; 3]| {
        let fixture = &fixture;
        async move {
            let states = async {
                loop {
                    let (_, jobs) = fixture.ocean.owner("GET /v1/jobs", json!({})).await;
                    let jobs = jobs["jobs"].as_array().unwrap().iter().rev();
                    let states: Vec<_> = jobs.map(|job| job["state"].clone()).collect();
                    if states == expected {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let done = timeout(SOON, states).await;
            done.unwrap_or_else(|_| panic!("never {expected:?}"));
        }
    };
    until(["running"; 3]).await;
    // As if this one had been removed while Ocean did not run.
    state.devices.remove(&phone.id).unwrap();
    let watching = tokio::spawn(end_with_devices(state.clone()));
    until(["stopped", "running", "running"]).await;
    state.devices.remove(&tablet.id).unwrap();
    until(["stopped", "stopped", "running"]).await;
    watching.abort();
}

#[tokio::test]
async fn a_turn_that_goes_on_after_a_restart_is_still_the_devices() {
    for removed_meanwhile in [false, true] {
        let work = tempfile::tempdir().unwrap();
        let script = [write(work.path(), "a")];
        let mut fixture = Fixture::new(&script).await;
        let (device, phone) = join(&fixture.ocean.state.devices, "Ana's phone", true);
        let (_, sent) = fixture.device(&phone, TURNS, fixture.turn()).await;
        fixture.question(&sent).await;

        let removed = removed_meanwhile.then_some(device.id.as_str());
        let owed = fixture.restart(&script, removed).await.continuations;
        let state = fixture.ocean.state.clone();
        assert_eq!(owed[0].1.device.as_ref(), Some(&device.id));
        let session = owed[0].0;
        let went_on = crate::turn_continuation::continue_after_restart(state.clone(), owed).await;
        use crate::turn_continuation::ContinuationOutcome::{Continued, Refused};
        assert!(state.runtime.pending_continuations().is_empty());
        if removed_meanwhile {
            let refused = Refused("device_not_connected".into());
            assert_eq!(went_on, [(session, refused)]);
            let session = state.runtime.session_detail(session).unwrap();
            let why = session.last_turn_error.unwrap();
            assert!(why.ends_with("device_not_connected"), "{why}");
            continue;
        }
        let Continued(turn) = went_on[0].1 else {
            panic!("{went_on:?}");
        };
        let turn = json!({ "turn_id": turn });
        fixture.question(&turn).await;
        state.devices.remove(&device.id).unwrap();
        fixture.stops(&turn).await;
    }
}

#[tokio::test]
async fn a_message_goes_on_after_a_restart_only_while_its_device_is_connected() {
    let resume = Some("resume");
    for (on_restart, recorded, removed) in [
        (Some("stop"), true, "never"),
        // A person wrote it, so it goes on without a word about restarts.
        (None, true, "before"),
        (None, true, "after"),
        (resume, true, "before"),
        (resume, true, "during"),
        (resume, true, "after"),
        // Ocean stopped before the session had the turn.
        (resume, false, "before"),
        (resume, false, "during"),
        (resume, false, "after"),
    ] {
        let case = format!("{on_restart:?} {recorded} {removed}");
        let script = [("bash", json!({ "command": "touch ran && sleep 60" }))];
        let mut fixture = Fixture::new(&script).await;
        let (device, phone) = join(&fixture.ocean.state.devices, "Ana's phone", true);
        let body = fixture.message(on_restart);
        let id = &body["message_id"];
        let (status, sent) = fixture.device(&phone, TURNS, body.clone()).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{sent}");
        fixture.question(&sent).await;
        if !recorded {
            std::fs::remove_dir_all(fixture.ocean.folder.path().join("sessions")).unwrap();
        }

        let gone = (removed == "before").then_some(device.id.as_str());
        let owed = fixture.restart(&script, gone).await;
        assert!(owed.continuations.is_empty(), "{case}");
        assert_eq!(owed.messages.len(), (on_restart != Some("stop")) as usize);
        fixture.let_agent("");
        let state = fixture.ocean.state.clone();
        if removed == "during" {
            state.devices.remove(&device.id).unwrap();
        }
        take_up(state.clone(), owed).await;
        let ran = Path::new(&fixture.workspace()).join("ran");
        let expected = if removed == "after" {
            let started = async {
                while !ran.exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            timeout(SOON * 4, started).await.expect("the turn goes on");
            state.devices.remove(&device.id).unwrap();
            ("cancelled", "cancelled", 2)
        } else {
            ("interrupted", "daemon_restarted", 1)
        };
        let message = fixture.ended_message(id).await;
        let (end, reason, attempt) = expected;
        assert_eq!(message["state"], end, "{case} {message}");
        assert_eq!(message["reason"], reason, "{case} {message}");
        assert_eq!(message["attempt"], attempt, "{case} {message}");
        assert_eq!(ran.exists(), removed == "after", "{case}");

        // It is over for good, whoever asks for it once more.
        let owed = fixture.restart(&script, None).await;
        assert!(owed.messages.is_empty() && owed.continuations.is_empty());
        let (status, again) = fixture.ocean.owner(TURNS, body.clone()).await;
        assert_eq!((status, &again["repeated"]), (StatusCode::OK, &json!(true)));
    }
}

#[tokio::test]
async fn a_message_stays_whose_it_was_when_another_repeats_it() {
    let work = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&[write(work.path(), "a")]).await;
    let ocean = &fixture.ocean;
    let (device, phone) = join(&ocean.state.devices, "Ana's phone", true);
    let (_, tablet) = join(&ocean.state.devices, "Ana's tablet", true);
    let bodies = [(); 3].map(|()| fixture.message(Some("resume")));
    let [own, sent, other] = &bodies;
    let first = [
        ocean.owner(TURNS, own.clone()).await,
        fixture.device(&phone, TURNS, sent.clone()).await,
        fixture.device(&tablet, TURNS, other.clone()).await,
    ];
    for (status, turn) in &first {
        assert_eq!(*status, StatusCode::ACCEPTED, "{turn}");
        fixture.question(turn).await;
    }
    let again = [
        fixture.device(&phone, TURNS, own.clone()).await,
        ocean.owner(TURNS, sent.clone()).await,
        fixture.device(&tablet, TURNS, sent.clone()).await,
        fixture.device(&phone, TURNS, other.clone()).await,
    ];
    for ((status, answer), turn) in again.iter().zip([0, 1, 1, 2]) {
        assert_eq!(
            (*status, &answer["repeated"]),
            (StatusCode::OK, &json!(true))
        );
        assert_eq!(answer["turn_id"], first[turn].1["turn_id"]);
    }
    // Only this computer reads results, also of what a device sent.
    let id = sent["message_id"].as_str().unwrap();
    for route in ["GET /v1/messages".into(), format!("GET /v1/messages/{id}")] {
        assert_eq!(ocean.owner(&route, json!({})).await.0, StatusCode::OK);
        let answer = fixture.device(&phone, &route, json!({})).await;
        let code = "not_allowed_from_device";
        refused(answer, StatusCode::FORBIDDEN, code, &route);
    }

    ocean.state.devices.remove(&device.id).unwrap();
    fixture.stops(&first[1].1).await;
    let message = fixture.ended_message(&sent["message_id"]).await;
    assert_eq!(message["reason"], "cancelled", "{message}");
    for (_, turn) in [&first[0], &first[2]] {
        fixture.question(turn).await;
    }
}

#[tokio::test]
async fn a_device_stops_a_message_by_the_id_it_was_sent_with() {
    for resumed in [false, true] {
        let script = [("bash", json!({ "command": "touch ran && sleep 60" }))];
        let mut fixture = Fixture::new(&script).await;
        let (_, phone) = join(&fixture.ocean.state.devices, "Ana's phone", false);
        let body = fixture.message(Some("resume"));
        let (_, sent) = fixture.ocean.owner(TURNS, body.clone()).await;
        fixture.question(&sent).await;
        let owed = fixture.restart(&script, None).await;
        assert_eq!(owed.messages.len(), 1);
        fixture.let_agent("");

        let state = fixture.ocean.state.clone();
        let mut waiting = Some(owed);
        if resumed {
            take_up(state.clone(), waiting.take().unwrap()).await;
        }
        let id = &body["message_id"];
        let route = format!("POST /v1/requests/{}/cancel", id.as_str().unwrap());
        let (status, answer) = fixture.device(&phone, &route, json!({})).await;
        assert_eq!((status, &answer["ok"]), (StatusCode::OK, &json!(true)));
        if let Some(owed) = waiting {
            take_up(state, owed).await;
        }
        let message = fixture.ended_message(id).await;
        assert_eq!(message["state"], "cancelled", "{message}");
        assert_eq!(message["reason"], "cancelled", "{message}");
        assert_eq!(message["attempt"], 1 + resumed as u8, "{message}");
    }
}

#[tokio::test]
async fn an_always_allow_does_not_outlive_the_run_that_a_restart_cut_off() {
    let work = tempfile::tempdir().unwrap();
    let script = [
        write(work.path(), "a"),
        ("bash", json!({ "command": "true" })),
        ("read", json!({ "path": "note" })),
    ];
    let mut fixture = Fixture::new(&script).await;
    let note = Path::new(&fixture.workspace()).join("note");
    std::fs::write(note, "what is allowed anyway").unwrap();
    let (_, phone) = join(&fixture.ocean.state.devices, "Ana's phone", true);
    let body = fixture.message(Some("resume"));
    let (_, sent) = fixture.device(&phone, TURNS, body.clone()).await;
    let first = fixture.question(&sent).await;
    let always = json!({ "decision": "allow_session" });
    let status = fixture.answers(&phone, &first, always).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fixture.question(&sent).await.tool, "bash");
    std::fs::remove_file(work.path().join("a")).unwrap();

    let owed = fixture.restart(&script, None).await;
    take_up(fixture.ocean.state.clone(), owed).await;
    let message = fixture.ended_message(&body["message_id"]).await;
    assert_eq!(
        (&message["state"], &message["attempt"]),
        (&json!("done"), &json!(2))
    );
    assert!(!work.path().join("a").exists());
    let session = serde_json::from_value(message["session_id"].clone()).unwrap();
    let session = fixture.ocean.state.runtime.session_detail(session).unwrap();
    let heard = serde_json::to_string(&session.messages).unwrap();
    assert_eq!(heard.matches("nobody can give it").count(), 2, "{heard}");
    assert!(heard.contains("what is allowed anyway"), "{heard}");
}

/// The device sends the start of a request and waits.
#[tokio::test]
async fn a_request_on_its_way_in_ends_with_the_device_or_the_door() {
    for (end, status, code) in [
        ("removed", StatusCode::UNAUTHORIZED, "device_not_connected"),
        ("closed", StatusCode::SERVICE_UNAVAILABLE, "door_closed"),
        ("stopped", StatusCode::SERVICE_UNAVAILABLE, "door_closed"),
    ] {
        let ocean = Ocean::open().await;
        let (device, phone) = join(&ocean.state.devices, "Ana's phone", true);
        let (body, more) = tokio::sync::mpsc::channel::<io::Result<&'static str>>(1);
        let more = tokio_stream::wrappers::ReceiverStream::new(more);
        body.send(Ok("{")).await.unwrap();
        let url = format!("http://127.0.0.1:{}/v1/agent/turns", ocean.port);
        let request = ocean.client.post(url).headers(ocean.headers(&phone));
        let request = request.header("content-type", "application/json");
        let request = request.body(reqwest::Body::wrap_stream(more)).send();
        let over = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            match end {
                "removed" => ocean.state.devices.remove(&device.id).unwrap(),
                "closed" => assert_eq!(ocean.access(false).await.0, StatusCode::OK),
                _ => ocean.state.shutdown.cancel(),
            }
        };
        let (answer, ()) = tokio::join!(timeout(SOON, request), over);
        let answer = answer.expect("an answer").unwrap();
        let answer = (answer.status(), answer.json().await.unwrap());
        refused(answer, status, code, end);
        drop(body);
    }
}

/// A phone that may send has the owner's machines in its chats as well. A change
/// waits for a person there too, and "always allow" is not one.
#[tokio::test]
async fn a_device_that_may_send_answers_for_a_machine_one_change_at_a_time() {
    let restart = json!({ "device": "workbench", "action": "restart" });
    let fixture = Fixture::new(&[(ocean_agent::DEVICE_ACTION_TOOL, restart)]).await;
    let state = &fixture.ocean.state;
    let machines = format!(
        r#"{}
        [[devices.workbench.actions]]
        name = "restart"
        argv = ["restart", "--requester", "{{requester}}"]
        writes = true
        daily_cap = 1
        cooldown_minutes = 1
        "#,
        crate::device_actions::test_devices()
    );
    std::fs::write(state.runtime.config_dir().join("devices.toml"), machines).unwrap();
    let (_, phone) = join(&state.devices, "Ana's phone", true);
    let mut turn = fixture.turn();
    turn["client_type"] = json!("surface-web");
    let (status, turn) = fixture.device(&phone, TURNS, turn).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{turn}");
    let question = fixture.question(&turn).await;
    assert_eq!(question.args["machine"], "workbench");
    for answer in [
        json!({ "decision": "allow" }),
        json!({ "decision": "allow_session", "by_person": true }),
    ] {
        let status = fixture.answers(&phone, &question, answer).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }
    // A yes would start ssh, and no test may.
    let deny = json!({ "decision": "deny" });
    assert_eq!(
        fixture.answers(&phone, &question, deny).await,
        StatusCode::OK
    );
    fixture.ended(&turn).await;
}
