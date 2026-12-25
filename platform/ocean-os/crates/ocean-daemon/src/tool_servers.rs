//! The tool servers (MCP) of this daemon: how they are doing, and what the owner
//! can ask of them.
//!
//! | Route | Answers |
//! |---|---|
//! | `GET /v1/mcp/servers` | every server and its state, see below |
//! | `POST /v1/mcp/reload` | the same, after a look at `ocean.toml` and a new try of every server that is not ready |
//! | `POST /v1/mcp/servers/{name}/test` | `server`, after it was asked for its tools |
//! | `POST /v1/mcp/servers/{name}/login` | begins a sign-in: `authorize_url`, `host` |
//! | `GET /v1/mcp/servers/{name}/login` | how the last sign-in goes: `state` is `pending`, `succeeded` or `failed` with a `message` |
//! | `PUT /v1/mcp/servers/{name}/login` | takes `{"address"}`, where the browser ended if it runs on another machine |
//! | `POST /v1/mcp/servers/{name}/logout` | forgets the login: `removed` |
//!
//! The first is readable like the session listing:
//! `{"servers":[{"name","state","reason","next_try_in_secs","tools"}],
//! "settings_problems":[..]}`, sorted by name. `state` is `starting`, `ready`,
//! `needs_sign_in`, `down` or `off`. A server that is down has a `reason` and
//! keeps its `tools`; without `next_try_in_secs` its settings have to be
//! corrected first. `settings_problems` says what of the `[[mcp.server]]` entries
//! is not in effect, in the form it has in `/health`. It holds no command, no
//! value of a variable or header, and of an address at most the host.
//!
//! All others need the owner's key. The sign-ins themselves are kept in
//! `ocean_mcp::McpServers`.

use std::sync::Arc;

use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use ocean_agent::ToolServers;
use ocean_mcp::McpServers;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    room_agent_authority::{operator, ApiError},
    AppState,
};

type Reply = Result<(StatusCode, Json<Value>), ApiError>;

pub(crate) async fn list(State(state): State<AppState>) -> Json<ToolServers> {
    Json(state.runtime.tool_servers())
}

pub(crate) async fn reload(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<ToolServers>, ApiError> {
    operator(&state, &headers)?;
    if let Some(servers) = state.runtime.current_tool_servers() {
        servers.retry().await;
    }
    Ok(Json(state.runtime.tool_servers()))
}

pub(crate) async fn test(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Reply {
    let servers = servers_with(&state, &headers, &name)?;
    let server = servers.test(&name).await.ok_or_else(unknown)?;
    ok(json!({ "server": server }))
}

pub(crate) async fn begin_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Reply {
    let servers = servers_with(&state, &headers, &name)?;
    match servers.begin_sign_in(&name).await {
        Ok(page) => ok(json!(page)),
        Err(error) => failed(StatusCode::CONFLICT, "sign_in_unavailable", &error),
    }
}

pub(crate) async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Reply {
    let servers = servers_with(&state, &headers, &name)?;
    let sign_in = servers.sign_in_state(&name);
    ok(json!(sign_in.ok_or_else(|| {
        ApiError::not_found("no_sign_in").saying("No sign-in to this tool server is under way.")
    })?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ended {
    address: String,
}

pub(crate) async fn paste(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    body: Result<Json<Ended>, JsonRejection>,
) -> Reply {
    let servers = servers_with(&state, &headers, &name)?;
    let Json(Ended { address }) = body.map_err(|_| ApiError::bad_request("invalid_request"))?;
    match servers.paste(&name, &address) {
        Ok(()) => ok(json!({})),
        Err(error) => failed(StatusCode::BAD_REQUEST, "address_refused", &error),
    }
}

pub(crate) async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Reply {
    let servers = servers_with(&state, &headers, &name)?;
    match servers.sign_out(&name).await {
        Ok(removed) => ok(json!({ "removed": removed })),
        Err(error) => failed(StatusCode::CONFLICT, "sign_out_failed", &error),
    }
}

/// The servers, if the owner asks and `name` is one of them.
fn servers_with(
    state: &AppState,
    headers: &HeaderMap,
    name: &str,
) -> Result<Arc<McpServers>, ApiError> {
    operator(state, headers)?;
    let servers = state.runtime.current_tool_servers();
    servers
        .filter(|servers| servers.status().iter().any(|server| server.name == name))
        .ok_or_else(unknown)
}

fn unknown() -> ApiError {
    ApiError::not_found("unknown_tool_server").saying("There is no tool server of this name.")
}

fn ok(mut answer: Value) -> Reply {
    answer["ok"] = true.into();
    Ok((StatusCode::OK, Json(answer)))
}

/// The errors of a sign-in quote neither a token nor what a server wrote.
fn failed(status: StatusCode, code: &str, error: &anyhow::Error) -> Reply {
    let answer = json!({ "ok": false, "error": code, "message": format!("{error:#}") });
    Ok((status, Json(answer)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::{to_bytes, Body};
    use axum::extract::Request as Incoming;
    use axum::http::{HeaderMap, Request, StatusCode};
    use axum::Router;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use crate::tests::{fake_convene_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
    use crate::{app_router, AllowedHosts, BrowserOrigins};

    const VARIABLES: [&str; 3] = ["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"];

    /// A daemon with these settings.
    async fn daemon(tmp: &tempfile::TempDir, settings: &str) -> Router {
        std::fs::write(tmp.path().join("ocean.toml"), settings).unwrap();
        let mut state = fake_convene_state(tmp);
        let runtime = (*state.runtime).clone();
        state.runtime = Arc::new(runtime.with_extensions(None).await);
        app_router(BrowserOrigins::default(), AllowedHosts::default(), true).with_state(state)
    }

    const OWNER: (&str, &str) = ("x-ocean-operator", "test-room-operator");

    async fn send(
        app: &Router,
        headers: &[(&str, &str)],
        route: &str,
        body: Value,
    ) -> (StatusCode, Value) {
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
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    async fn get(app: &Router, path: &str) -> Value {
        let (status, body) = send(app, &[], &format!("GET {path}"), Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        body
    }

    #[tokio::test]
    async fn the_listing_names_every_server_its_state_and_what_is_wrong() {
        let _env = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&VARIABLES);
        let tmp = tempfile::tempdir().unwrap();
        let settings = r#"
            [[mcp.server]]
            name = "written-out"
            url = "https://tools.example.invalid/mcp"
            headers = { Authorization = "Bearer placeholder" }

            [[mcp.server]]
            name = "resting"
            command = "never-started"
            enabled = false

            [[mcp.server]]
            name = "unreachable"
            url = "http://127.0.0.1:1/api/s/placeholder/mcp"

            [[mcp.server]]
            name = "missing"
            command = "/opt/placeholder/tool-server"

            [[mcp.server]]
            name = "place__holder"
            command = "placeholder"
            "#;
        let app = daemon(&tmp, settings).await;
        let mut body = get(&app, "/v1/mcp/servers").await;
        while body.to_string().contains("starting") {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            body = get(&app, "/v1/mcp/servers").await;
        }
        let text = body.to_string();
        assert!(!text.contains("placeholder"), "{text}");
        for (index, why) in [
            (0, "could not be started"),
            (2, "request to the MCP server failed"),
            (3, "tools.env"),
        ] {
            let server = body["servers"][index].as_object_mut().unwrap();
            let reason = server.remove("reason").unwrap();
            assert!(reason.as_str().unwrap().contains(why), "{reason}");
            let next_try = server.remove("next_try_in_secs");
            assert_eq!(next_try.is_none(), why == "tools.env");
        }
        let problems = body["settings_problems"].take();
        let sections = problems.as_array().unwrap();
        assert_eq!(sections.len(), 2, "{problems}");
        assert_eq!(
            (&sections[0]["line"], &sections[1]["line"]),
            (&json!(2), &json!(20))
        );
        assert!(sections.iter().all(|p| p["section"] == "mcp.server"));
        assert_eq!(get(&app, "/health").await["settings_problems"], problems);
        assert_eq!(
            body,
            json!({ "settings_problems": null, "servers": [
                { "name": "missing", "state": "down", "tools": [] },
                { "name": "resting", "state": "off", "tools": [] },
                { "name": "unreachable", "state": "down", "tools": [] },
                { "name": "written-out", "state": "down", "tools": [] },
            ] })
        );
    }
    /// A tool server and its sign-in server.
    async fn tool_server(headers: HeaderMap, request: Incoming) -> (StatusCode, String) {
        let origin = format!("http://{}", headers["host"].to_str().unwrap());
        let path = request.uri().path().to_owned();
        let body = to_bytes(request.into_body(), usize::MAX).await.unwrap();
        let answer = match path.as_str() {
            "/mcp"
                if headers
                    .get("authorization")
                    .is_some_and(|it| it == "Bearer access") =>
            {
                let message: Value = serde_json::from_slice(&body).unwrap();
                let result = match message["method"].as_str().unwrap() {
                    "initialize" => json!({"protocolVersion": "2025-06-18", "capabilities": {}}),
                    "tools/list" => json!({"tools": [{"name": "run"}]}),
                    _ => return (StatusCode::ACCEPTED, String::new()),
                };
                json!({"jsonrpc": "2.0", "id": message["id"], "result": result})
            }
            "/mcp" => return (StatusCode::UNAUTHORIZED, String::new()),
            "/.well-known/oauth-protected-resource/mcp" => json!({
                "resource": format!("{origin}/mcp"),
                "authorization_servers": [origin],
            }),
            "/.well-known/oauth-authorization-server" => json!({
                "issuer": origin,
                "authorization_endpoint": format!("{origin}/agree"),
                "token_endpoint": format!("{origin}/token"),
                "registration_endpoint": format!("{origin}/register"),
                "code_challenge_methods_supported": ["S256"],
            }),
            "/register" => json!({"client_id": "ocean"}),
            "/token" => json!({"access_token": "access", "token_type": "bearer"}),
            _ => return (StatusCode::NOT_FOUND, String::new()),
        };
        (StatusCode::OK, answer.to_string())
    }

    #[tokio::test]
    async fn the_owner_signs_in_tests_and_signs_out() {
        let _env = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&VARIABLES);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = Router::new().fallback(tool_server);
        tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let tmp = tempfile::tempdir().unwrap();
        let app = daemon(&tmp, "").await;

        // An entry written after the start counts at once.
        let entry = format!("[[mcp.server]]\nname = 'notes'\nurl = 'http://{address}/mcp'\n");
        std::fs::write(tmp.path().join("ocean.toml"), entry).unwrap();
        let call = |route: &'static str, body: Value| {
            let app = app.clone();
            async move { send(&app, &[OWNER], route, body).await }
        };
        let (status, listed) = call("POST /v1/mcp/reload", json!({})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed["servers"][0]["state"], "needs_sign_in", "{listed}");

        const LOGIN: &str = "GET /v1/mcp/servers/notes/login";
        const PASTE: &str = "PUT /v1/mcp/servers/notes/login";
        const TEST: &str = "POST /v1/mcp/servers/notes/test";
        const LOGOUT: &str = "POST /v1/mcp/servers/notes/logout";
        let (status, answer) = call(LOGIN, json!({})).await;
        assert_eq!(
            (status, &answer["error"]),
            (StatusCode::NOT_FOUND, &json!("no_sign_in"))
        );
        let (status, page) = call("POST /v1/mcp/servers/notes/login", json!({})).await;
        assert_eq!(
            (status, &page["host"]),
            (StatusCode::OK, &json!("127.0.0.1")),
            "{page}"
        );
        assert_eq!(
            call(LOGIN, json!({})).await.1,
            json!({"ok": true, "state": "pending"})
        );

        let page = page["authorize_url"].as_str().unwrap();
        let page = reqwest::Url::parse(page).unwrap();
        let asked = |name: &str| {
            let pair = page.query_pairs().find(|(key, _)| key == name);
            pair.unwrap().1.into_owned()
        };
        let ended = |state: &str| format!("{}?code=code&state={state}", asked("redirect_uri"));
        let (status, answer) = call(PASTE, json!({"address": ended("guessed")})).await;
        assert_eq!(
            (status, &answer["error"]),
            (StatusCode::BAD_REQUEST, &json!("address_refused"))
        );
        let (status, _) = call(PASTE, json!({"address": ended(&asked("state"))})).await;
        assert_eq!(status, StatusCode::OK);
        while call(LOGIN, json!({})).await.1["state"] == "pending" {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(call(LOGIN, json!({})).await.1["state"], "succeeded");

        let ready = json!({"name": "notes", "state": "ready", "tools": ["run"]});
        assert_eq!(
            call(TEST, json!({})).await.1,
            json!({"ok": true, "server": ready})
        );
        assert_eq!(
            call(LOGOUT, json!({})).await.1,
            json!({"ok": true, "removed": true})
        );
        assert_eq!(
            call(LOGOUT, json!({})).await.1,
            json!({"ok": true, "removed": false})
        );
        let tested = call(TEST, json!({})).await.1;
        assert_eq!(tested["server"]["state"], "needs_sign_in", "{tested}");
    }

    #[tokio::test]
    async fn only_the_owner_can_ask_anything_of_a_server() {
        let _env = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&VARIABLES);
        let tmp = tempfile::tempdir().unwrap();
        let app = daemon(&tmp, "").await;
        // Nor does it count from now on.
        let entry = "[[mcp.server]]\nname = 'late'\ncommand = 'late'\nenabled = false\n";
        std::fs::write(tmp.path().join("ocean.toml"), entry).unwrap();
        for route in [
            "POST /v1/mcp/reload",
            "POST /v1/mcp/servers/late/test",
            "POST /v1/mcp/servers/late/login",
            "GET /v1/mcp/servers/late/login",
            "PUT /v1/mcp/servers/late/login",
            "POST /v1/mcp/servers/late/logout",
        ] {
            for (headers, expected) in [
                (vec![], StatusCode::SERVICE_UNAVAILABLE),
                (vec![(OWNER.0, "wrong")], StatusCode::FORBIDDEN),
                (vec![OWNER, ("cookie", "a=b")], StatusCode::FORBIDDEN),
            ] {
                let body = json!({"address": "http://localhost/?state=x"});
                let (status, answer) = send(&app, &headers, route, body).await;
                assert_eq!(status, expected, "{route} {answer}");
            }
        }
        assert_eq!(get(&app, "/v1/mcp/servers").await["servers"], json!([]));

        let body = json!({});
        let (status, answer) = send(&app, &[OWNER], "POST /v1/mcp/servers/other/test", body).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(answer["error"], "unknown_tool_server");
        let body = json!({});
        let (status, answer) = send(&app, &[OWNER], "POST /v1/mcp/servers/late/login", body).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(answer["message"].as_str().unwrap().contains("program"));
    }
}
