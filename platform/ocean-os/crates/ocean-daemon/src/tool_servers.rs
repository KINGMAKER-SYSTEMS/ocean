//! `GET /v1/mcp/servers`: which tool servers (MCP) there are and how they are
//! doing.
//!
//! `{"servers":[{"name","state","reason","next_try_in_secs","tools"}],
//! "settings_error"}`, sorted by name. `state` is `starting`, `ready`,
//! `needs_sign_in`, `down` or `off`. A server that is down has a `reason` and
//! keeps its `tools`; without `next_try_in_secs` its settings have to be
//! corrected first. `settings_error` is there while `ocean.toml` cannot be read.
//!
//! Readable like the session listing. It changes nothing and holds no address,
//! command, or value of a variable or header.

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
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use crate::tests::{fake_convene_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
    use crate::{app_router, AllowedHosts, BrowserOrigins};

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
            "#,
        )
        .unwrap();
        let mut state = fake_convene_state(&tmp);
        let runtime = (*state.runtime).clone();
        state.runtime = Arc::new(runtime.with_extensions(None).await);
        let app =
            app_router(BrowserOrigins::default(), AllowedHosts::default(), true).with_state(state);
        let get = || {
            let app = app.clone();
            async move {
                let request = Request::get("/v1/mcp/servers").body(Body::empty()).unwrap();
                let response = app.oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                serde_json::from_slice::<Value>(&body).unwrap()
            }
        };

        let mut body = get().await;
        let reason = body["servers"][1]["reason"].take();
        let reason = reason.as_str().unwrap();
        assert!(reason.contains("tools.env"), "{reason}");
        assert!(!reason.contains("placeholder"), "{reason}");
        assert_eq!(
            body,
            json!({ "servers": [
                { "name": "resting", "state": "off", "tools": [] },
                { "name": "written-out", "state": "down", "reason": null, "tools": [] },
            ] })
        );

        std::fs::write(&settings, "secret = placeholder").unwrap();
        let body = get().await;
        let error = body["settings_error"].as_str().unwrap();
        assert!(error.contains("ocean.toml") && !error.contains("placeholder"));
        assert_eq!(body["servers"].as_array().unwrap().len(), 2);
    }
}
