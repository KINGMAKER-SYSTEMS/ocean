//! `GET /v1/mcp/servers`: which tool servers (MCP) there are and how they are
//! doing.
//!
//! `{"servers":[{"name","state","reason","next_try_in_secs","tools"}],
//! "settings_problems":[..]}`, sorted by name. `state` is `starting`, `ready`,
//! `needs_sign_in`, `down` or `off`. A server that is down has a `reason` and
//! keeps its `tools`; without `next_try_in_secs` its settings have to be
//! corrected first. `settings_problems` says what of the `[[mcp.server]]` entries
//! is not in effect, in the form it has in `/health`.
//!
//! Readable like the session listing. It changes nothing and holds no command,
//! no value of a variable or header, and of an address at most the host.

use axum::{extract::State, Json};
use ocean_agent::ToolServers;

use crate::AppState;

pub(crate) async fn list(State(state): State<AppState>) -> Json<ToolServers> {
    Json(state.runtime.tool_servers())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use axum::Router;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use crate::tests::{fake_convene_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
    use crate::{app_router, AllowedHosts, BrowserOrigins};

    async fn get(app: &Router, path: &str) -> Value {
        let request = Request::get(path).body(Body::empty()).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn the_listing_names_every_server_its_state_and_what_is_wrong() {
        let _env = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
        let tmp = tempfile::tempdir().unwrap();
        let settings = tmp.path().join("ocean.toml");
        std::fs::write(
            &settings,
            r#"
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
            "#,
        )
        .unwrap();
        let mut state = fake_convene_state(&tmp);
        let runtime = (*state.runtime).clone();
        state.runtime = Arc::new(runtime.with_extensions(None).await);
        let app =
            app_router(BrowserOrigins::default(), AllowedHosts::default(), true).with_state(state);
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
}
