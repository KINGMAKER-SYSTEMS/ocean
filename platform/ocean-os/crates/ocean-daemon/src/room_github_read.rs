//! Owner-local, pinned GitHub repository reads for room turns.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

use async_trait::async_trait;
use ocean_runtime::{AgentTool, AgentToolResult, SharedTool};
use serde_json::{json, Value};

use crate::room_agent_authority::{
    authorized_github_pin, current_binding_on, GITHUB_READ_CAPABILITY as TOOL,
};
use crate::room_profile::{resolve_slot_token, GithubPin};
use crate::room_tools::{truncate_chars, RoomTurnBinding};

const API_ORIGIN: &str = "https://api.github.com";
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);

pub(crate) fn granted_tool(b: &RoomTurnBinding) -> Option<SharedTool> {
    live(b)?;
    Some(tool_for(b, API_ORIGIN))
}

pub(crate) fn tool_for(b: &RoomTurnBinding, origin: &str) -> SharedTool {
    Arc::new(GithubReadTool {
        binding: b.clone(),
        origin: origin.into(),
        requests: AtomicUsize::new(0),
    })
}

fn live(b: &RoomTurnBinding) -> Option<(GithubPin, ocean_store::RoomProfile)> {
    let room = &b.admission.room;
    b.state.rooms.read(|store| {
        let binding = current_binding_on(
            store,
            room,
            &b.admission.agent_member_id,
            b.admission.generation,
        )
        .ok()??;
        if binding.agent_definition_digest != b.admission.package.definition_digest {
            return None;
        }
        let profile = store.room_profile(room).ok()??;
        let pin = authorized_github_pin(&binding, Some(&profile))?;
        (!b.cancel.is_cancelled()).then_some((pin, profile))
    })
}

struct GithubReadTool {
    binding: RoomTurnBinding,
    origin: String,
    requests: AtomicUsize,
}

struct Request {
    path: String,
    kind: &'static str,
    list: bool,
}

fn number(args: &Value, key: &str, default: u64, max: u64) -> Result<u64, &'static str> {
    let n = args.get(key).map_or(Some(default), Value::as_u64);
    n.filter(|n| (1..=max).contains(n))
        .ok_or("number out of range")
}

fn parse(args: &Value, repo: u64) -> Result<Request, &'static str> {
    let fields = args.as_object().ok_or("invalid arguments")?;
    let (kind, dir) = match args.get("kind").and_then(Value::as_str) {
        Some("issue") => ("issue", "issues"),
        Some("pull_request") => ("pull", "pulls"),
        Some("commit") => ("commit", "commits"),
        _ => return Err("kind must be issue, pull_request or commit"),
    };
    let path = format!("/repositories/{repo}/{dir}");
    let key = if kind == "commit" { "sha" } else { "number" };
    let allowed = if fields.contains_key(key) {
        &["kind", key][..]
    } else if kind == "commit" {
        &["kind", "per_page", "page"][..]
    } else {
        &["kind", "per_page", "page", "state"][..]
    };
    if fields.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err("unexpected argument");
    }
    if let Some(id) = args.get(key) {
        let id = if kind == "commit" {
            id.as_str()
                .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or("invalid SHA")?
                .to_owned()
        } else {
            number(args, key, 1, u32::MAX.into())?.to_string()
        };
        return Ok(Request {
            path: format!("{path}/{id}"),
            kind,
            list: false,
        });
    }
    let per_page = number(args, "per_page", 30, 100)?;
    let page = number(args, "page", 1, 100)?;
    let mut path = format!("{path}?per_page={per_page}&page={page}");
    if kind != "commit" {
        match args.get("state").map_or(Some("open"), Value::as_str) {
            Some("open") => path.push_str("&state=open"),
            Some("closed") => path.push_str("&state=closed"),
            Some("all") => path.push_str("&state=all"),
            _ => return Err("state must be open, closed or all"),
        }
    }
    Ok(Request {
        path,
        kind,
        list: true,
    })
}

/// Text fields only: no diffs, file lists, attachments or profile data.
fn project(kind: &str, v: &Value, token: &str) -> Value {
    let t = |p: &str| {
        v.pointer(p)
            .and_then(Value::as_str)
            .map(|s| truncate_chars(&s.replace(token, "[redacted]"), 4_000))
    };
    if kind == "commit" {
        return json!({"sha": t("/sha"), "message": t("/commit/message"),
            "author": t("/commit/author/name"), "date": t("/commit/author/date")});
    }
    json!({"number": v.get("number").and_then(Value::as_u64), "title": t("/title"), "state": t("/state"),
        "author": t("/user/login"), "body": t("/body"),
        "is_pull_request": kind == "pull" || v.get("pull_request").is_some()})
}

impl GithubReadTool {
    async fn fetch(&self, r: &Request, token: &str) -> Result<Value, &'static str> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "upstream_error")?;
        let mut response = client
            .get(format!("{}{}", self.origin, r.path))
            .header("user-agent", "ocean-room-agent/1.0")
            .header("accept", "application/vnd.github+json")
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| "upstream_unreachable")?;
        let spent = response
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|v| v == "0");
        match response.status().as_u16() {
            300..=399 => return Err("redirect_refused"),
            429 => return Err("rate_limited"),
            403 if spent => return Err("rate_limited"),
            404 => return Err("not_found"),
            200..=299 => {}
            _ => return Err("upstream_error"),
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "upstream_error")? {
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err("response_too_large");
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| "upstream_error")
    }
}

#[async_trait]
impl AgentTool for GithubReadTool {
    fn name(&self) -> &str {
        TOOL
    }

    fn description(&self) -> &str {
        "Read GitHub issues, pull requests and commits for the approved repository. Supply number or sha to get one, or omit it to list."
    }

    fn writes_files(&self) -> bool {
        false
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "required": ["kind"], "additionalProperties": false, "properties": {
            "kind": {"type": "string", "enum": ["issue", "pull_request", "commit"]},
            "number": {"type": "integer"}, "sha": {"type": "string"},
            "state": {"type": "string", "enum": ["open", "closed", "all"]},
            "per_page": {"type": "integer"}, "page": {"type": "integer"}}})
    }

    async fn execute(&self, _tool_call_id: &str, args: Value) -> Result<AgentToolResult, String> {
        let b = &self.binding;
        b.require_grant(TOOL, TOOL)?;
        let Some((pin, profile)) = live(b) else {
            return b.refused(
                TOOL,
                "reauthorization_required",
                "Owner must re-grant github_read",
            );
        };
        let request = parse(&args, pin.repository_id)
            .or_else(|message| b.refused(TOOL, "invalid_args", message))?;
        let token =
            resolve_slot_token(&profile, &pin.slot).or_else(|code| b.refused(TOOL, code, code))?;
        let _permit = READS
            .try_acquire()
            .or_else(|_| b.refused(TOOL, "busy", "GitHub reader busy"))?;
        // Reserve a worst-case response against the turn's 8 MiB budget.
        if self.requests.fetch_add(1, Ordering::Relaxed) >= 16 {
            return b.refused(TOOL, "budget_exceeded", "GitHub read budget exhausted");
        }
        if live(b).is_none() || !b.audit(TOOL, "admitted", "read") {
            return b.refused(
                TOOL,
                "authority_unavailable",
                "GitHub read authority unavailable",
            );
        }
        let value = tokio::select! {
            _ = b.cancel.cancelled() => Err("authority_changed"),
            result = self.fetch(&request, &token) => result,
        }
        .or_else(|code| b.refused(TOOL, code, code))?;

        let result = match value.as_array() {
            Some(items) if request.list && items.len() <= 100 => {
                json!(items
                    .iter()
                    .map(|i| project(request.kind, i, &token))
                    .collect::<Vec<_>>())
            }
            None if !request.list && value.is_object() => project(request.kind, &value, &token),
            _ => return b.refused(TOOL, "invalid_response", "invalid_response"),
        };
        let text = format!("Untrusted GitHub data:\n{result}");
        if text.len() > MAX_RESPONSE_BYTES {
            return b.refused(
                TOOL,
                "response_too_large",
                "GitHub result exceeds byte limit",
            );
        }
        if live(b).is_none() {
            return b.refused(TOOL, "authority_changed", "GitHub read authority changed");
        }
        if !b.audit(TOOL, "allowed", "read") {
            return Err("GitHub read audit unavailable".into());
        }
        Ok(AgentToolResult::text(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistent_rooms::authorized_room_agent_session_id;
    use crate::room_agent_authority::{admit_room_agent, room_agent_authorize, AdmissionTrigger};
    use crate::room_operator::OPERATOR_HEADER;
    use crate::tests::{
        isolated_room_fixture_state, process_env_guard_async, write_agent_fixture, TestEnvRestore,
    };
    use axum::extract::{Path, State};
    use axum::http::{header, HeaderMap, StatusCode, Uri};
    use axum::response::{IntoResponse, Response};
    use axum::{Json, Router};
    use chrono::Utc;
    use ocean_core::{RoomKey, RoomParticipant, RoomParticipantKind};
    use ocean_store::RoomStore;
    use std::sync::Mutex;
    use tokio_util::sync::CancellationToken;

    /// Process environment these tests write, restored before the env lock releases.
    const ENV: &[&str] = &[
        "OCEAN_AUTH_FILE",
        "OCEAN_CODEX_AUTH_FILE",
        "OCEAN_CONFIG_DIR",
        "OCEAN_MODEL",
        "OCEAN_YOLO",
        "OCEAN_AGENTS_DIR",
        "OCEAN_TEST_GH_TOKEN",
    ];

    /// One disposable fixture turn: the binding the reader is built on, plus
    /// the admission permit and config dir that keep it alive.
    struct Fixture {
        binding: RoomTurnBinding,
        _permit: crate::turn_limiter::TurnPermit,
        _tmp: tempfile::TempDir,
    }

    /// A Local room whose agent `doer` requests `github_read` and is bound
    /// with `grants`, plus one live admission for it. The pinned profile and
    /// token slot are always present, so the grant alone decides whether
    /// `granted_tool` yields a reader.
    async fn admitted_room(grants: &[&str]) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let agents = tmp.path().join("agents");
        write_agent_fixture(
            &agents,
            "doer",
            "model = 'fake-ok'\ncapabilities = ['github_read']\n",
            Some("do things"),
        );
        std::env::set_var("OCEAN_AGENTS_DIR", &agents);
        let state = isolated_room_fixture_state(&tmp);
        let key = RoomKey::new("github-read");
        state
            .rooms
            .write(|store| {
                store.create(key.clone(), "GitHub read", None, Utc::now())?;
                store.replace_owner_identity(&ocean_store::OwnerIdentity {
                    participant_id: "human".into(),
                    display_name: "Human".into(),
                })?;
                store.add_participant(
                    &key,
                    RoomParticipant {
                        id: "human".into(),
                        kind: RoomParticipantKind::Human,
                        display_name: "Human".into(),
                    },
                    Utc::now(),
                )?;
                store.bootstrap_local_room_agent(
                    &key,
                    "human",
                    RoomParticipant {
                        id: "doer".into(),
                        kind: RoomParticipantKind::Agent,
                        display_name: "Doer".into(),
                    },
                    "doer",
                    "fixture-operator",
                    Utc::now(),
                )?;
                Ok::<_, ocean_store::RoomStoreError>(())
            })
            .unwrap();
        let input = ocean_store::PutRoomProfileInput {
            repos: vec![ocean_store::RepoRef {
                alias: "src".into(),
                remote: "https://github.com/o/n.git".into(),
                default_branch: None,
                resource_id: None,
                github_repository_id: Some(4242),
                credential_slot: Some("GH_TOKEN".into()),
            }],
            tools: vec![],
            credential_slots: vec![ocean_store::CredentialSlot {
                name: "GH_TOKEN".into(),
                purpose: String::new(),
                required: false,
                resolvers: vec!["env:OCEAN_TEST_GH_TOKEN".into()],
            }],
            default_resource_id: None,
            agent_defaults: Default::default(),
            agent_mention_convening: false,
            updated_by: "fixture-operator".into(),
            decision_id: uuid::Uuid::new_v4().to_string(),
            request_digest: uuid::Uuid::new_v4().to_string(),
        };
        state
            .rooms
            .write(|store| store.put_room_profile(&key, input, Utc::now()).unwrap());
        let mut headers = HeaderMap::new();
        headers.insert(OPERATOR_HEADER, "test-room-operator".parse().unwrap());
        let (status, json) = room_agent_authorize(
            State(state.clone()),
            Path(key.to_string()),
            headers,
            Ok(Json(
                serde_json::from_value(json!({
                    "decision_id": uuid::Uuid::new_v4().to_string(),
                    "agent_member_id": "doer",
                    "agent_package_id": "doer",
                    "owner_member_id": "human",
                    "room_capability_grants": grants,
                    "activation_policy": "task_and_thread",
                }))
                .unwrap(),
            )),
        )
        .await;
        assert!(status.is_success(), "{status}: {json:?}");
        assert_eq!(
            json.0["binding"]["github_read"]["effective"],
            grants.contains(&"github_read")
        );
        let (admission, permit) =
            admit_room_agent(&state, &key, "doer", "doer", AdmissionTrigger::Explicit)
                .await
                .expect("admitted");
        let session_id = authorized_room_agent_session_id(&key, "doer", admission.generation);
        let tracker = crate::room_agent_runs::RunTracker::start(
            state.clone(),
            key.clone(),
            "doer",
            session_id,
            uuid::Uuid::new_v4(),
            Some(1),
            Some(1),
            std::env::temp_dir().display().to_string(),
        )
        .unwrap();
        Fixture {
            binding: RoomTurnBinding {
                state,
                admission,
                session_id,
                cancel: CancellationToken::new(),
                thread_root: Some(1),
                tracker: Arc::new(Mutex::new(tracker)),
            },
            _permit: permit,
            _tmp: tmp,
        }
    }

    /// A loopback stand-in for `api.github.com`. `reply` maps a request path
    /// to its response; every served request is recorded with its bearer.
    async fn fake_github(
        reply: impl Fn(&str) -> Response + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<(String, Option<String>)>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let reply = Arc::new(reply);
        let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
            let log = log.clone();
            let reply = reply.clone();
            async move {
                log.lock().unwrap().push((
                    uri.to_string(),
                    headers
                        .get(header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned),
                ));
                reply(uri.path())
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (origin, seen)
    }

    /// The text a tool result carries.
    fn text_of(result: &AgentToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|content| match content {
                ocean_protocol::Content::Text { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn granted_tool_is_none_without_a_live_grant() {
        let _guard = process_env_guard_async().await;
        let _env = TestEnvRestore::capture(ENV);
        let room = admitted_room(&[]).await;
        assert!(granted_tool(&room.binding).is_none());
        // A directly built reader refuses before any request leaves the machine.
        let reader = tool_for(&room.binding, "http://127.0.0.1:9");
        let err = reader
            .execute("c", json!({"kind": "issue"}))
            .await
            .unwrap_err();
        assert!(err.contains("not granted"), "{err}");
    }

    #[tokio::test]
    async fn normal_json_reply_comes_back_from_the_origin() {
        let _guard = process_env_guard_async().await;
        let _env = TestEnvRestore::capture(ENV);
        std::env::set_var("OCEAN_TEST_GH_TOKEN", "github_pat_fixture");
        let room = admitted_room(&["github_read"]).await;
        assert!(granted_tool(&room.binding).is_some());
        let (origin, seen) = fake_github(|path| match path {
            "/repositories/4242/issues/7" => Json(json!({
                "number": 7,
                "title": "normal reply",
                "state": "open",
                "user": {"login": "octocat"},
                "body": "token github_pat_fixture inline",
            }))
            .into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        })
        .await;
        let reader = tool_for(&room.binding, &origin);
        let result = reader
            .execute("c", json!({"kind": "issue", "number": 7}))
            .await
            .unwrap();
        let text = text_of(&result);
        assert!(text.starts_with("Untrusted GitHub data:\n"), "{text}");
        assert!(text.contains("\"title\":\"normal reply\""), "{text}");
        assert!(text.contains("octocat"), "{text}");
        assert!(
            text.contains("[redacted]") && !text.contains("github_pat_"),
            "{text}"
        );
        assert_eq!(
            *seen.lock().unwrap(),
            vec![(
                "/repositories/4242/issues/7".to_string(),
                Some("Bearer github_pat_fixture".to_string()),
            )]
        );
    }

    #[tokio::test]
    async fn oversized_reply_is_refused() {
        let _guard = process_env_guard_async().await;
        let _env = TestEnvRestore::capture(ENV);
        std::env::set_var("OCEAN_TEST_GH_TOKEN", "github_pat_fixture");
        let room = admitted_room(&["github_read"]).await;
        let (origin, _seen) =
            fake_github(|_| vec![b'x'; MAX_RESPONSE_BYTES + 1].into_response()).await;
        let reader = tool_for(&room.binding, &origin);
        let err = reader
            .execute("c", json!({"kind": "issue"}))
            .await
            .unwrap_err();
        assert_eq!(err, "response_too_large");
    }

    #[tokio::test]
    async fn non_2xx_status_is_an_error_result() {
        let _guard = process_env_guard_async().await;
        let _env = TestEnvRestore::capture(ENV);
        std::env::set_var("OCEAN_TEST_GH_TOKEN", "github_pat_fixture");
        let room = admitted_room(&["github_read"]).await;
        let (origin, _seen) = fake_github(|path| match path {
            "/repositories/4242/issues/7" => StatusCode::NOT_FOUND.into_response(),
            "/repositories/4242/issues/8" => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            _ => StatusCode::FOUND.into_response(),
        })
        .await;
        let reader = tool_for(&room.binding, &origin);
        for (number, code) in [
            (7, "not_found"),
            (8, "upstream_error"),
            (9, "redirect_refused"),
        ] {
            let err = reader
                .execute("c", json!({"kind": "issue", "number": number}))
                .await
                .unwrap_err();
            assert_eq!(err, code);
        }
    }
}
