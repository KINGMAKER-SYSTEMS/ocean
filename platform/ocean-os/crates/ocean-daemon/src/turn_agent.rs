//! The folder agent a turn runs as.
//!
//! A turn that names no agent runs as plain Ocean. A turn that names one runs
//! as that agent or not at all: plain Ocean would ignore every limit the folder
//! declares. The name is resolved once, before the turn has a session, a
//! message row or a request, so a refusal leaves nothing behind.

use axum::{
    extract::{FromRequest, Request},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use ocean_agent::agentdir::{discover, ResolveError};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::json;

use super::{
    agents_root,
    persistent_rooms::{resolve_named_agent, ResolvedAgent},
};

/// The agent a request names. A blank name means none.
pub(crate) fn named_agent(agent: Option<String>) -> Option<String> {
    let name = agent?.trim().to_owned();
    (!name.is_empty()).then_some(name)
}

/// Capture the agent's settings at admission; without a name there are none.
/// A caller that requires a named agent also requires a tool list and no
/// subprocess tools.
pub(crate) fn resolve_turn_agent(
    name: Option<&str>,
    required: bool,
) -> Result<ResolvedAgent, String> {
    let Some(name) = name else {
        return if required {
            Err("required_named_agent_missing".into())
        } else {
            Ok(ResolvedAgent::default())
        };
    };
    let agent = resolve_named_agent(name).map_err(unavailable)?;
    // An explicit `tools = []` runs with no tools, so nothing below
    // (including the subprocess rule) applies to it.
    if required && !agent.tool_allowlist.as_ref().is_some_and(Vec::is_empty) {
        if agent.tool_allowlist.is_none() {
            return Err("required_named_agent_tools_unavailable".into());
        }
        // The legacy subprocess builder launches before tool filtering.
        // Strict process admission needs a separate authority contract.
        if agent.subprocess_caps.is_some() {
            return Err("required_named_agent_subprocess_unsupported".into());
        }
    }
    Ok(agent)
}

fn unavailable(error: ResolveError) -> String {
    let refusal = format!("named_agent_unavailable: {error}");
    match error {
        ResolveError::InvalidName(_) | ResolveError::NotFound(_) => {
            let installed = discover(&agents_root());
            let installed = if installed.is_empty() {
                "none".into()
            } else {
                installed.join(", ")
            };
            format!("{refusal}; installed agents: {installed}")
        }
        ResolveError::Config(..) | ResolveError::Io(..) => refusal,
    }
}

/// The body of a route that runs plain Ocean only. One that names an agent is
/// refused, because this route could not run it as that agent.
pub(crate) struct PlainTurn<T>(pub(crate) T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for PlainTurn<T> {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        #[derive(Deserialize)]
        struct Body<T> {
            agent: Option<String>,
            #[serde(flatten)]
            request: T,
        }

        let Json(body) = Json::<Body<T>>::from_request(request, state)
            .await
            .map_err(IntoResponse::into_response)?;
        match named_agent(body.agent) {
            None => Ok(Self(body.request)),
            Some(name) => {
                let error = format!(
                    "named_agent_unavailable: this route runs no agent; \
                     send {name:?} to POST /v1/agent/turns"
                );
                let refusal = Json(json!({ "ok": false, "error": error }));
                Err((StatusCode::BAD_REQUEST, refusal).into_response())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app_router,
        cors::BrowserOrigins,
        host_guard::AllowedHosts,
        session_messages::{Owed, SessionMessages},
        tests::{
            canonical_test_workspace, capture_sent_tools, isolated_room_fixture_state,
            process_env_guard_async, write_agent_fixture, TestEnvRestore, WritesOnce,
        },
        turn_continuation::{continue_after_restart, take_up},
        AppState,
    };
    use axum::body::Body;
    use serde_json::Value;
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };
    use tower::ServiceExt;

    const TURNS: &str = "/v1/agent/turns";

    /// A daemon with these agent folders, and the tools each of its turns
    /// offered the model.
    struct Fixture {
        state: AppState,
        offered: Arc<Mutex<Vec<Vec<String>>>>,
        dir: tempfile::TempDir,
        _env: TestEnvRestore,
        _guard: tokio::sync::MutexGuard<'static, ()>,
    }

    /// A daemon on these files, and the tools each of its turns offers.
    fn daemon(dir: &tempfile::TempDir) -> (AppState, Arc<Mutex<Vec<Vec<String>>>>) {
        let mut state = isolated_room_fixture_state(dir);
        let offered = capture_sent_tools(&mut state);
        let model = ocean_runtime::FAKE_TOOL_MODEL;
        state.runtime.set_model(model).unwrap();
        (state, offered)
    }

    impl Fixture {
        async fn new(agents: &[(&str, &str)]) -> Self {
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
            let dir = tempfile::tempdir().unwrap();
            let (state, offered) = daemon(&dir);
            std::env::set_var("OCEAN_LONGHOUSE_PREPARE", "0");
            let root = dir.path().join("agents");
            std::env::set_var("OCEAN_AGENTS_DIR", &root);
            for (name, config) in agents {
                write_agent_fixture(&root, name, config, None);
            }
            Self {
                state,
                offered,
                dir,
                _env: env,
                _guard: guard,
            }
        }

        /// Keep the messages in a file. Returns what the daemon before left to continue.
        async fn keep_messages(&mut self) -> Owed {
            let (file, runtime) = (self.dir.path().join("m.db"), &self.state.runtime);
            let shutdown = self.state.shutdown.clone();
            let opened = SessionMessages::open(&file, runtime, None, shutdown).await;
            let (messages, owed) = opened.unwrap();
            self.state.session_messages = messages;
            owed
        }

        /// Send a turn with these extra fields to a route of the real router.
        async fn post(&self, route: &str, fields: Value) -> (StatusCode, Value) {
            let mut body = json!({
                "prompt": "ping",
                "transcript": "ping",
                "cwd": canonical_test_workspace(self.dir.path()),
            });
            let fields = fields.as_object().unwrap().clone();
            body.as_object_mut().unwrap().extend(fields);
            let request = Request::post(route)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let app = app_router(BrowserOrigins::default(), AllowedHosts::default(), true)
                .with_state(self.state.clone());
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let text = String::from_utf8_lossy(&bytes);
            let body = serde_json::from_slice(&bytes);
            (status, body.unwrap_or_else(|_| panic!("{route}: {text}")))
        }

        /// Start a turn and return its answer.
        async fn start(&self, agent: Option<&str>) -> Value {
            let (status, answer) = self.post(TURNS, json!({ "agent": agent })).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
            answer
        }

        /// Let the model write a file once instead, before the first turn.
        fn model_writes(&mut self, file: &std::path::Path) {
            Arc::get_mut(&mut self.state.runtime)
                .expect("runtime not yet shared")
                .set_test_turn_provider(Arc::new(WritesOnce(file.into())));
        }

        async fn asks_for_permission(&self) {
            let permissions = &self.state.permissions;
            tokio::time::timeout(Duration::from_secs(20), async {
                while permissions.read().await.is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the write waits for a permission");
        }

        async fn ended(&self, turn: &Value) {
            let session = serde_json::from_value(turn["session_id"].clone()).unwrap();
            let runtime = &self.state.runtime;
            let ended = tokio::time::timeout(
                Duration::from_secs(20),
                // The turn holds its session until it has ended.
                runtime.session_operation(session),
            );
            drop(ended.await.expect("the turn ends"));
        }

        /// The tools a turn of this agent offers the model.
        async fn tools_of(&self, agent: Option<&str>) -> Vec<String> {
            self.ended(&self.start(agent).await).await;
            let mut offered = std::mem::take(&mut *self.offered.lock().unwrap());
            assert_eq!(offered.len(), 1);
            offered[0].sort();
            offered.remove(0)
        }
    }

    #[tokio::test]
    async fn a_wrong_agent_name_stops_the_turn_on_every_route() {
        let fixture = Fixture::new(&[("reader", "tools = ['read']"), ("typo", "tool = []")]).await;
        let unknown = "no agent \"raeder\" under agents root; installed agents: reader, typo";
        let invalid = "invalid agent name: \"../reader\"; installed agents: reader, typo";
        let broken =
            "agent \"typo\" agent.toml: line 1: unknown field `tool`, did you mean `tools`?";
        let no_agents = "this route runs no agent; send \"reader\" to POST /v1/agent/turns";
        for (route, fields, reason) in [
            (TURNS, json!({"agent": "raeder"}), unknown),
            (
                TURNS,
                json!({"agent": "raeder", "message_id": uuid::Uuid::new_v4()}),
                unknown,
            ),
            (
                TURNS,
                json!({"agent": "raeder", "exact_model": true}),
                unknown,
            ),
            (
                TURNS,
                json!({"agent": "raeder", "require_named_agent": true}),
                unknown,
            ),
            (TURNS, json!({"agent": "../reader"}), invalid),
            (TURNS, json!({"agent": "typo"}), broken),
            ("/v1/prompt", json!({"agent": "reader"}), no_agents),
            ("/v1/requests", json!({"agent": "reader"}), no_agents),
            ("/v1/agent/voice", json!({"agent": "reader"}), no_agents),
        ] {
            let (status, answer) = fixture.post(route, fields.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{route} {fields}");
            assert_eq!(answer["ok"], false);
            assert_eq!(
                answer["error"],
                format!("named_agent_unavailable: {reason}")
            );
        }
        let state = &fixture.state;
        assert!(state.runtime.list_sessions(None).unwrap().is_empty());
        assert!(state.requests.read().await.is_empty());
        assert!(state.agent_events.subscribe_with_full_replay().0.is_empty());
        assert!(fixture.offered.lock().unwrap().is_empty(), "no model call");

        assert_eq!(fixture.tools_of(Some("reader")).await, ["read"]);
    }

    #[tokio::test]
    async fn a_blank_agent_name_means_no_agent() {
        let fixture = Fixture::new(&[]).await;
        let plain = fixture.tools_of(None).await;
        assert!(plain.iter().any(|name| name == "write"), "{plain:?}");
        assert_eq!(fixture.tools_of(Some(" ")).await, plain);
        let (status, answer) = fixture.post("/v1/prompt", json!({"agent": " "})).await;
        assert_eq!((status, &answer["ok"]), (StatusCode::OK, &json!(true)));
    }

    #[tokio::test]
    async fn capabilities_and_tools_each_limit_a_turn() {
        let fixture = Fixture::new(&[
            ("capable", "capabilities = ['builtin:read', 'ls']"),
            (
                "both",
                "capabilities = ['builtin:read', 'ls']\ntools = ['read', 'write']",
            ),
            ("open", "capabilities = []"),
        ])
        .await;
        assert_eq!(fixture.tools_of(Some("capable")).await, ["ls", "read"]);
        assert_eq!(fixture.tools_of(Some("both")).await, ["read"]);
        let open = fixture.tools_of(Some("open")).await;
        assert_eq!(open, fixture.tools_of(None).await);
    }

    const TOOL: &str = ocean_agent::DEVICE_ACTION_TOOL;

    /// Every kind of client that sends turns, and the limits of an agent.
    #[tokio::test]
    async fn the_owners_machines_are_offered_only_where_a_person_can_answer() {
        let fixture = Fixture::new(&[
            ("reader", "tools = ['read']"),
            ("keeper", "tools = ['read', 'device_action']"),
            ("limited", "capabilities = ['builtin:read']"),
            (
                "granted",
                "capabilities = ['builtin:read', 'device_action']",
            ),
            (
                "roomy",
                "capabilities = ['read', 'device:workbench:status']",
            ),
            ("bare", "tools = []"),
        ])
        .await;
        let tools = async |fields: Value| {
            let (status, answer) = fixture.post(TURNS, fields).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
            fixture.ended(&answer).await;
            let offered = std::mem::take(&mut *fixture.offered.lock().unwrap());
            assert_eq!(offered.len(), 1);
            offered.into_iter().next().unwrap()
        };
        let from = |client: &str| json!({ "client_type": client, "decision_token": "secret" });
        // Without machines nothing is added, and the name in a list is no mistake.
        let before = tools(from("tui")).await;
        assert!(!before.iter().any(|name| name == TOOL), "{before:?}");
        let keeper = json!({ "client_type": "tui", "decision_token": "secret", "agent": "keeper" });
        assert_eq!(tools(keeper.clone()).await, ["read"]);

        let file = fixture.state.runtime.config_dir().join("devices.toml");
        std::fs::write(&file, crate::device_actions::test_devices()).unwrap();
        for client in ["tui", "surface-web", "surface-tauri", "surface-extension"] {
            let offered = tools(from(client)).await;
            let (machines, others): (Vec<_>, Vec<_>) =
                offered.into_iter().partition(|name| name == TOOL);
            assert_eq!(machines, [TOOL], "{client}");
            if client == "tui" {
                assert_eq!(others, before, "nothing else changed");
            }
            let silent = tools(json!({ "client_type": client })).await;
            assert!(!silent.iter().any(|name| name == TOOL), "{client}");
        }
        for client in [
            "factory",
            "cli",
            "agentsworld-chat",
            "surface-slack",
            "ocean-imessage",
            "leo-voice",
            "ocean-subagent",
            "heartbeat",
            "ocean-room/planning",
            "somebody-else",
        ] {
            let offered = tools(from(client)).await;
            assert!(!offered.iter().any(|name| name == TOOL), "{client}");
        }
        assert!(!tools(json!({ "decision_token": "secret" }))
            .await
            .iter()
            .any(|name| name == TOOL));

        for (agent, expected) in [
            ("reader", &["read"][..]),
            ("keeper", &["read", TOOL]),
            ("limited", &["read"]),
            ("granted", &["read", TOOL]),
            ("roomy", &["read"]),
            ("bare", &[]),
        ] {
            let mut fields = keeper.clone();
            fields["agent"] = json!(agent);
            assert_eq!(tools(fields).await, expected, "{agent}");
        }
    }

    /// The person started the turn, but nobody may be there when Ocean resumes it.
    /// A wake that arrives in the same chat has nobody in front of it either.
    #[tokio::test]
    async fn a_turn_that_ocean_resumes_has_no_machines() {
        // A turn with a `message_id` goes on under the name of its own client.
        for message_id in [None, Some(uuid::Uuid::new_v4())] {
            let config = "tools = ['write', 'device_action']\nyolo = false";
            let mut fixture = Fixture::new(&[("writer", config)]).await;
            let file = fixture.state.runtime.config_dir().join("devices.toml");
            std::fs::write(file, crate::device_actions::test_devices()).unwrap();
            fixture.model_writes(&fixture.dir.path().join("written.txt"));
            fixture.keep_messages().await;
            let fields = json!({
                "agent": "writer",
                "client_type": "tui",
                "decision_token": "secret",
            });
            let mut first = fields.clone();
            first["message_id"] = json!(message_id);
            let (status, turn) = fixture.post(TURNS, first).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{turn}");
            fixture.asks_for_permission().await;

            (fixture.state, fixture.offered) = daemon(&fixture.dir);
            fixture.state.runtime.interrupt_unfinished_turns();
            let owed = fixture.keep_messages().await;
            take_up(fixture.state.clone(), owed).await;
            fixture.ended(&turn).await;

            for (client, expected) in [
                ("agentsworld-wake", &["write"][..]),
                ("tui", &["write", TOOL]),
            ] {
                let mut next = fields.clone();
                next["session_id"] = turn["session_id"].clone();
                next["client_type"] = json!(client);
                let (status, turn) = fixture.post(TURNS, next).await;
                assert_eq!(status, StatusCode::ACCEPTED, "{turn}");
                fixture.ended(&turn).await;
                let offered = fixture.offered.lock().unwrap().clone();
                assert_eq!(offered.first().unwrap(), &["write"], "the resumed turn");
                assert_eq!(offered.last().unwrap(), expected, "{client}");
            }
        }
    }

    /// The fixture daemon skips all approvals.
    #[tokio::test]
    async fn only_yolo_false_makes_a_turn_ask_for_permission() {
        let mut fixture =
            Fixture::new(&[("careful", "yolo = false"), ("eager", "yolo = true")]).await;
        let file = fixture.dir.path().join("written.txt");
        fixture.model_writes(&file);
        for (agent, asks) in [
            (None, false),
            (Some("eager"), false),
            (Some("careful"), true),
        ] {
            let turn = fixture.start(agent).await;
            if asks {
                fixture.asks_for_permission().await;
                let turn_id = turn["turn_id"].as_str().unwrap();
                let cancel = format!("/v1/requests/{turn_id}/cancel");
                assert_eq!(fixture.post(&cancel, json!({})).await.0, StatusCode::OK);
            }
            fixture.ended(&turn).await;
            assert_eq!(file.exists(), !asks, "{agent:?}");
            let _ = std::fs::remove_file(&file);
        }
    }

    /// The daemon stops while the first turn of a chat waits for a permission.
    #[tokio::test]
    async fn a_first_turn_goes_on_as_its_agent_after_a_restart_or_not_at_all() {
        for removed in [false, true] {
            let config = "tools = ['write']\nyolo = false";
            let mut fixture = Fixture::new(&[("writer", config)]).await;
            fixture.model_writes(&fixture.dir.path().join("written.txt"));
            let fields = json!({"agent": "writer", "require_named_agent": true});
            let (status, turn) = fixture.post(TURNS, fields).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{turn}");
            fixture.asks_for_permission().await;
            if removed {
                std::fs::remove_dir_all(fixture.dir.path().join("agents/writer")).unwrap();
            }

            (fixture.state, fixture.offered) = daemon(&fixture.dir);
            let runtime = fixture.state.runtime.clone();
            assert!(runtime.interrupt_unfinished_turns().is_empty());
            let owed = runtime.pending_continuations();
            assert_eq!(owed.len(), 1);
            continue_after_restart(fixture.state.clone(), owed).await;
            fixture.ended(&turn).await;

            let session = serde_json::from_value(turn["session_id"].clone()).unwrap();
            let saved = runtime.session_detail(session).unwrap();
            let offered = fixture.offered.lock().unwrap().clone();
            if removed {
                assert!(offered.is_empty(), "no model call");
                assert_eq!(
                    saved.last_turn_error.unwrap(),
                    "not continued after the daemon restart: named_agent_unavailable: \
                     no agent \"writer\" under agents root; installed agents: none"
                );
            } else {
                assert_eq!(offered, [["write"]]);
                assert!(saved.durable_turn.unwrap().agent_strict);
            }
        }
    }
}
