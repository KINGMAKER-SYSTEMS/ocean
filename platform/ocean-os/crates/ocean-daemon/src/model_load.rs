//! Human menu action only: warm Ollama without selecting a model or sending a turn.
use axum::{extract::State, http::StatusCode, Json};
use ocean_providers::{LocalModelSource, ProviderEnv, ProviderId};
use serde_json::{json, Value};
use std::time::Duration;
use tracing::instrument::WithSubscriber;

use super::AppState;

#[derive(serde::Deserialize)]
pub(super) struct LoadRequest {
    route: String,
}

type Reply = (StatusCode, Json<Value>);
const OLLAMA_ONLY: &str = "loading is only supported for Ollama models";

fn error(status: StatusCode, message: &str) -> Reply {
    (status, Json(json!({"ok": false, "error": message})))
}

struct Target {
    source: LocalModelSource,
    root: String,
    model: String,
    endpoint: String,
}

/// Resolve configured endpoints only; never accept a caller-supplied URL.
fn resolve(env: &ProviderEnv, route: &str) -> Result<Target, Reply> {
    let missing = || error(StatusCode::NOT_FOUND, "unknown model route");
    let (provider, id) = route.split_once('/').ok_or_else(missing)?;
    let (mut source, model, endpoint) = match provider {
        "ollama" => (
            ocean_providers::local_model_sources(env)
                .into_iter()
                .find(|source| source.provider == ProviderId::Ollama)
                .ok_or_else(missing)?,
            id,
            "local".to_owned(),
        ),
        "mesh" => {
            let (model, name) = id.rsplit_once('@').ok_or_else(missing)?;
            let peer = ocean_providers::mesh_peers(env)
                .into_iter()
                .find(|peer| peer.name == name)
                .ok_or_else(missing)?;
            (
                LocalModelSource {
                    provider: ProviderId::Mesh,
                    base_url: peer.base_url,
                    bearer: None,
                },
                model,
                peer.name,
            )
        }
        _ => return Err(error(StatusCode::BAD_REQUEST, OLLAMA_ONLY)),
    };
    if model.is_empty() {
        return Err(missing());
    }
    source.base_url = source.base_url.trim().trim_end_matches('/').to_owned();
    let root = source
        .base_url
        .strip_suffix("/v1")
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, OLLAMA_ONLY))?
        .to_owned();
    Ok(Target {
        source,
        root,
        model: model.into(),
        endpoint,
    })
}

fn authorized(target: &Target, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match &target.source.bearer {
        Some(secret) => request.bearer_auth(secret.expose()),
        None => request,
    }
}

async fn get(
    client: &reqwest::Client,
    target: &Target,
    url: String,
) -> Result<Value, reqwest::Error> {
    authorized(target, client.get(url))
        .timeout(Duration::from_secs(3))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
}

pub(super) async fn model_load(
    State(state): State<AppState>,
    Json(request): Json<LoadRequest>,
) -> Reply {
    start(&state.provider_logins.models_provider_env(), &request.route).await
}

async fn start(env: &ProviderEnv, route: &str) -> Reply {
    let target = match resolve(env, route) {
        Ok(target) => target,
        Err(reply) => return reply,
    };
    let client = reqwest::Client::new();
    if target.source.provider == ProviderId::Mesh {
        let tags = get(&client, &target, format!("{}/api/tags", target.root)).await;
        if !tags.is_ok_and(|body| body["models"].is_array()) {
            return error(StatusCode::BAD_REQUEST, OLLAMA_ONLY);
        }
    }
    let listing = match get(
        &client,
        &target,
        format!("{}/models", target.source.base_url),
    )
    .await
    {
        Ok(listing) if listing["data"].is_array() => listing,
        _ => return error(StatusCode::BAD_GATEWAY, "model endpoint did not answer"),
    };
    if !listing["data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|model| model["id"] == target.model)
    {
        return error(StatusCode::NOT_FOUND, "model is not listed by the endpoint");
    }
    let running = match get(&client, &target, format!("{}/api/ps", target.root)).await {
        Ok(running) if running["models"].is_array() => running,
        _ => return error(StatusCode::BAD_GATEWAY, "model endpoint did not answer"),
    };
    let loaded_before: Vec<_> = running["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|model| model["name"].as_str())
        .map(str::to_owned)
        .collect();
    let reply = (
        StatusCode::ACCEPTED,
        Json(json!({
            "ok": true, "state": "loading", "endpoint": target.endpoint,
            "loaded_before": loaded_before,
        })),
    );
    tokio::spawn(async move {
        match preload(&client, &target).await {
            Ok(()) => tracing::info!(model = %target.model, endpoint = %target.endpoint, "Ollama preload completed"),
            Err(error) => tracing::warn!(model = %target.model, endpoint = %target.endpoint, %error, "Ollama preload failed"),
        }
    }.with_current_subscriber());
    reply
}

async fn preload(client: &reqwest::Client, target: &Target) -> Result<(), String> {
    let response = authorized(target, client.post(format!("{}/api/generate", target.root)))
        .timeout(Duration::from_secs(600))
        .json(&json!({"model": target.model}))
        .send()
        .await
        .map_err(|_| "Ollama preload request failed".to_owned())?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|_| "could not read Ollama preload response".to_owned())?;
    let mut done = false;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let body: Value = serde_json::from_str(line)
            .map_err(|_| "unexpected Ollama preload response".to_owned())?;
        if let Some(error) = body["error"].as_str() {
            return Err(safe_error(error));
        }
        done = body["done"] == true;
    }
    if !status.is_success() {
        return Err(format!("Ollama preload HTTP {status}"));
    }
    if !done {
        return Err("Ollama preload response missing done: true".into());
    }
    Ok(())
}

/// Provider errors are untrusted: redact credentials before bounding log text.
fn safe_error(text: &str) -> String {
    use std::sync::LazyLock;
    static PATTERNS: LazyLock<Vec<regex::Regex>> = LazyLock::new(|| {
        [
            r#"(?i)[a-z][a-z0-9+.-]*://[^\s"<>]+"#,
            r"(?i)\b(?:set-cookie|cookie)\b[^\r\n]*",
            r"(?i)\b(?:bearer|basic)\s+[^\s,;]+",
            r#"(?i)\b(?:[\w-]*token|[\w-]*_key|[\w-]*secret|[\w-]*password|[\w-]*signature)\b[\s"']*[:=]\s*[^\r\n,;]+"#,
            r"[A-Za-z0-9_+/=-]{32,}",
        ]
        .into_iter()
        .map(|pattern| regex::Regex::new(pattern).expect("valid redaction regex"))
        .collect()
    });
    let mut text = text.to_owned();
    for pattern in PATTERNS.iter() {
        text = pattern.replace_all(&text, "[redacted]").into_owned();
    }
    text.chars().take(512).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_model_discovery::tests::{stub_endpoint, stub_endpoint_on, StubEndpoint};
    use std::sync::{atomic::Ordering, Arc, Mutex};

    fn env(base: &str, mesh: bool) -> ProviderEnv {
        ProviderEnv {
            vars: [(
                if mesh {
                    "OCEAN_MESH_PEERS"
                } else {
                    "OCEAN_OLLAMA_BASE_URL"
                }
                .into(),
                if mesh {
                    format!("studio={base}")
                } else {
                    base.into()
                },
            )]
            .into(),
            auth_file: None,
            codex_auth_file: None,
        }
    }

    async fn ollama() -> StubEndpoint {
        let stub = stub_endpoint_on(
            "127.0.0.1:0",
            &["new-model"],
            None,
            &[],
            &[],
            &[],
            Some(&[("new-model", "digest")]),
        )
        .await;
        *stub.running.lock().unwrap() = Some(json!({"models": [{"name": "old-model"}]}));
        stub
    }

    async fn wait_for_generate(stub: &StubEndpoint) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while stub.generate.bodies.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("background generate started");
    }

    #[tokio::test]
    async fn model_load_local_is_background_and_sends_only_model() {
        let stub = ollama().await;
        stub.generate.hold.store(true, Ordering::SeqCst);
        let (status, Json(body)) = tokio::time::timeout(
            Duration::from_secs(3),
            start(&env(&stub.base_url, false), "ollama/new-model"),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(
            body,
            json!({"ok": true, "state": "loading", "endpoint": "local",
            "loaded_before": ["old-model"]})
        );
        wait_for_generate(&stub).await;
        assert_eq!(
            *stub.generate.bodies.lock().unwrap(),
            vec![json!({"model": "new-model"})]
        );
        assert_eq!(
            stub.running.lock().unwrap().as_ref().unwrap()["models"][0]["name"],
            "old-model"
        );
        stub.generate.release.notify_one();
        tokio::time::timeout(Duration::from_secs(3), stub.generate.finished.notified())
            .await
            .unwrap();
        assert_eq!(
            stub.running.lock().unwrap().as_ref().unwrap()["models"][0]["name"],
            "new-model"
        );
        stub.stop();
    }

    #[tokio::test]
    async fn model_load_normalizes_trailing_slashes() {
        let stub = ollama().await;
        for mesh in [false, true] {
            let route = if mesh {
                "mesh/new-model@studio"
            } else {
                "ollama/new-model"
            };
            let environment = env(&format!("{}/", stub.base_url), mesh);
            let target = resolve(&environment, route).unwrap_or_else(|_| panic!("valid route"));
            assert_eq!(target.source.base_url, stub.base_url);
            assert_eq!(start(&environment, route).await.0, StatusCode::ACCEPTED);
            tokio::time::timeout(Duration::from_secs(3), stub.generate.finished.notified())
                .await
                .unwrap();
        }
        assert_eq!(stub.generate.bodies.lock().unwrap().len(), 2);
        stub.stop();
    }

    #[tokio::test]
    async fn model_load_preload_requires_completion_marker() {
        use axum::{routing::post, Router};
        for (response, success) in [
            ("", false),
            ("<html>proxy</html>", false),
            (r#"{}"#, false),
            (r#"{"done":false}"#, false),
            (r#"{"done":"true"}"#, false),
            (r#"{"done":true}"#, true),
            ("{\"done\":false}\n{\"done\":true}\n", true),
            ("{\"done\":true}\n{\"error\":\"runner failed\"}\n", false),
        ] {
            let app = Router::new().route("/api/generate", post(move || async move { response }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let root = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let target = resolve(&env(&format!("{root}/v1"), false), "ollama/new-model")
                .unwrap_or_else(|_| panic!("valid route"));
            assert_eq!(
                preload(&reqwest::Client::new(), &target).await.is_ok(),
                success
            );
            server.abort();
        }
    }

    #[test]
    fn model_load_errors_are_redacted_before_truncation() {
        for detail in [
            "https://user:password@host/path?token=hidden#secret",
            "s3://user:password@host/path?signature=hidden#secret",
            "Bearer hidden",
            "Basic hidden",
            "token=hidden",
            "api_key=hidden",
            "client_secret=hidden",
            "password=hidden",
            "signature=hidden",
            "Cookie=session=hidden; other=hidden",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        ] {
            let message = safe_error(&format!("runner failed {detail}"));
            assert!(message.starts_with("runner failed"));
            assert!(!message.contains("hidden"));
            assert!(!message.contains("AAAAAAAA"));
            assert!(!message.contains("user:password@"));
        }
        assert_eq!(safe_error(&"!".repeat(600)).len(), 512);
    }

    #[tokio::test]
    async fn model_load_mesh_peer() {
        let stub = ollama().await;
        let (status, Json(body)) = start(&env(&stub.base_url, true), "mesh/new-model@studio").await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body["endpoint"], "studio");
        assert_eq!(body["loaded_before"], json!(["old-model"]));
        tokio::time::timeout(Duration::from_secs(3), stub.generate.finished.notified())
            .await
            .unwrap();
        assert_eq!(
            *stub.generate.bodies.lock().unwrap(),
            vec![json!({"model": "new-model"})]
        );
        stub.stop();
    }

    #[tokio::test]
    async fn model_load_rejects_non_ollama_targets() {
        let stub = stub_endpoint(&["new-model"], None).await;
        for (environment, route) in [
            (env(&stub.base_url, false), "openai/gpt-5"),
            (
                env(stub.base_url.trim_end_matches("/v1"), false),
                "ollama/new-model",
            ),
            (env(&stub.base_url, true), "mesh/new-model@studio"),
            (env("http://127.0.0.1:0/v1", true), "mesh/new-model@studio"),
        ] {
            let (status, Json(body)) = start(&environment, route).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{route}");
            assert_eq!(body, json!({"ok": false, "error": OLLAMA_ONLY}));
        }
        assert!(stub.generate.bodies.lock().unwrap().is_empty());
        stub.stop();
    }

    #[tokio::test]
    async fn model_load_unknown_route_or_unlisted_model_is_404() {
        let stub = ollama().await;
        for (environment, route) in [
            (env(&stub.base_url, false), "unknown"),
            (env(&stub.base_url, false), "ollama/not-served"),
            (env(&stub.base_url, true), "mesh/new-model@unknown"),
            (env(&stub.base_url, true), "mesh/not-served@studio"),
            (env(&stub.base_url, true), "ollama/new-model"),
        ] {
            assert_eq!(
                start(&environment, route).await.0,
                StatusCode::NOT_FOUND,
                "{route}"
            );
        }
        assert!(stub.generate.bodies.lock().unwrap().is_empty());
        stub.stop();
    }

    #[tokio::test]
    async fn model_load_unreachable_endpoint_or_missing_ps_is_502() {
        let stub = ollama().await;
        *stub.running.lock().unwrap() = None;
        assert_eq!(
            start(&env(&stub.base_url, false), "ollama/new-model")
                .await
                .0,
            StatusCode::BAD_GATEWAY
        );
        stub.stop();
        assert_eq!(
            start(&env("http://127.0.0.1:0/v1", false), "ollama/new-model")
                .await
                .0,
            StatusCode::BAD_GATEWAY
        );
    }

    #[tokio::test]
    async fn model_load_preload_forwards_bearer_and_detects_error_body() {
        use axum::{http::HeaderMap, routing::post, Router};
        let app = Router::new().route(
            "/api/generate",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["authorization"], "Bearer fixture-secret");
                assert_eq!(body, json!({"model": "new-model"}));
                // Ollama can report an error in a successful HTTP response.
                Json(json!({"error": "runner could not start"}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let target = Target {
            source: LocalModelSource {
                provider: ProviderId::Ollama,
                base_url: format!("{root}/v1"),
                bearer: ocean_providers::SecretString::new("fixture-secret"),
            },
            root,
            model: "new-model".into(),
            endpoint: "local".into(),
        };
        assert_eq!(
            preload(&reqwest::Client::new(), &target).await,
            Err("runner could not start".into())
        );
        server.abort();
    }

    #[derive(Clone)]
    struct LogWriter(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for LogWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogWriter {
        type Writer = Self;
        fn make_writer(&'a self) -> Self {
            self.clone()
        }
    }

    #[tokio::test]
    async fn model_load_failed_preload_logs_ollama_error_without_loading() {
        let stub = ollama().await;
        *stub.generate.failure.lock().unwrap() = Some("not enough memory for weights".into());
        let logs = LogWriter(Arc::default());
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(logs.clone())
            .finish();
        async {
            assert_eq!(
                start(&env(&stub.base_url, false), "ollama/new-model")
                    .await
                    .0,
                StatusCode::ACCEPTED
            );
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
                    if text.contains("Ollama preload failed")
                        && text.contains("not enough memory for weights")
                    {
                        assert!(text.contains("WARN"));
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("failure logged with Ollama error");
        }
        .with_subscriber(subscriber)
        .await;
        assert_eq!(
            stub.running.lock().unwrap().as_ref().unwrap()["models"],
            json!([{"name": "old-model"}])
        );
        stub.stop();
    }
}
