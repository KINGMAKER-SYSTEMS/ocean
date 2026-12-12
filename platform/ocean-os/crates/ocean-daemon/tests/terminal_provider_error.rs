//! Exercise the shipped HTTP routes and provider retry/timeout path in an isolated daemon.
use axum::{http::StatusCode, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn terminal_provider_error_is_visible_in_request_and_session() {
    for (timeout, expected, persisted) in [
        (
            false,
            "status 429",
            "provider returned an error (status 429)",
        ),
        (
            true,
            "agent turn exceeded 1s timeout",
            "provider_round_timeout",
        ),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let upstream = Router::new().route(
            "/v1/chat/completions",
            post(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    if timeout {
                        std::future::pending::<()>().await;
                    }
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        [("Retry-After", "0")],
                        Json(json!({"error": {"code": "1302", "message": "fixture rate limit"}})),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        std::fs::create_dir(root.join("config")).unwrap();
        let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        drop(reservation);
        let member = format!("fixture-{}", uuid::Uuid::new_v4());
        let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"));
        command.env_clear();
        for key in ["PATH", "SYSTEMROOT", "TMPDIR", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let mut daemon = Daemon(
            command
                .env("HOME", root)
                .env("USERPROFILE", root)
                .env("XDG_CONFIG_HOME", root.join("xdg"))
                .env("OCEAN_CONFIG_DIR", root.join("config"))
                .env("OCEAN_AUTH_FILE", root.join("auth.json"))
                .env("OCEAN_CODEX_AUTH_FILE", root.join("codex-auth.json"))
                .env("CLAUDE_CONFIG_DIR", root.join("claude"))
                .env("OCEAN_MEMBER_ID", &member)
                .env("OCEAN_BIND", address.to_string())
                .env("OCEAN_UNSUPERVISED", "1")
                .env("OCEAN_LONGHOUSE_MODE", "disabled")
                .env("OCEAN_MODEL", "glm/glm-5.3")
                .env("OCEAN_GLM_API_KEY", "fixture-key")
                .env("OCEAN_GLM_BASE_URL", &provider)
                // Never fall back to a real provider.
                .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.3")
                .env("OCEAN_RETRY_MAX_ATTEMPTS", "3")
                .env(
                    "OCEAN_PROVIDER_ROUND_TIMEOUT_SECS",
                    if timeout { "1" } else { "30" },
                )
                .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
                .current_dir(root)
                .stdin(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let base = format!("http://{address}");
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                assert!(
                    daemon.0.try_wait().unwrap().is_none(),
                    "fixture daemon exited"
                );
                if let Ok(response) = client.get(format!("{base}/v1/identity")).send().await {
                    let identity: Value = response.json().await.unwrap();
                    assert_eq!(identity["member_id"], member, "not the fixture daemon");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("fixture daemon startup");

        let ack: Value = client
            .post(format!("{base}/v1/agent/turns"))
            .json(&json!({"prompt": "ping", "cwd": root, "client_type": "test"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ack["ok"], true, "{ack}");
        let request = tokio::time::timeout(Duration::from_secs(35), async {
            loop {
                let body: Value = client
                    .get(format!("{base}/v1/requests"))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if let Some(request) = body["requests"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["request_id"] == ack["turn_id"] && r["state"] == "errored")
                {
                    break request.clone();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("turn should reach errored state");
        let error = request["error"].as_str().expect("terminal error field");
        assert!(error.contains(expected), "{request}");
        assert_eq!(request["error"], request["message"]);
        if timeout {
            // A silent hang gets exactly one clean retry before the turn fails.
            assert_eq!(calls.load(Ordering::SeqCst), 2);
        } else {
            assert_eq!(calls.load(Ordering::SeqCst), 3);
            assert!(
                error.contains("retried") && error.contains("1302"),
                "{error}"
            );
        }

        let detail: Value = client
            .get(format!(
                "{base}/v1/sessions/{}",
                ack["session_id"].as_str().unwrap()
            ))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(detail["session"]["last_turn_status"], "failed");
        assert_eq!(detail["session"]["last_turn_error"], error);

        // Live detail can report the original error, but the durable session
        // must never retain raw provider bodies.
        let filename = format!("{}.json", ack["session_id"].as_str().unwrap());
        let path = std::fs::read_dir(root.join("config/sessions"))
            .unwrap()
            .map(|entry| entry.unwrap().path().join(&filename))
            .find(|path| path.is_file())
            .expect("persisted session");
        let stored = std::fs::read_to_string(path).unwrap();
        let session: Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(session["last_turn_error"], persisted);
        assert!(!stored.contains("fixture rate limit"));
        drop(daemon);
        server.abort();
    }
}
