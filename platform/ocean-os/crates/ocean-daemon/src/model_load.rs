//! `POST /v1/models/load`: preload one Ollama model, on this machine or on a
//! mesh peer, so the first turn does not wait 20-60 s for it.
//!
//! Ollama holds a limited set of models, and loading one can unload another
//! that someone is using. The reply therefore names what is loaded on that
//! endpoint before the load starts (`loaded_before`). The load itself is
//! Ollama's documented preload, `POST <root>/api/generate` with only a model,
//! run in the background; the endpoint's discovery is refreshed when it ends.
//! This is a menu action for people and is deliberately not an agent tool.

use super::local_model_discovery::{shared, LocalModelDiscovery};
use axum::{http::StatusCode, Json};
use ocean_providers::{LocalModelSource, ProviderEnv, ProviderId};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const NOT_OLLAMA: &str = "loading is only supported for Ollama models";
/// Reading `/api/tags` and `/api/ps` before the load starts.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Loading a large model into memory can take minutes.
const PRELOAD_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, serde::Deserialize)]
pub(super) struct ModelLoadRequest {
    route: String,
}

type Refusal = (StatusCode, Value);

fn refuse(status: StatusCode, error: impl Into<String>) -> Refusal {
    (status, json!({"ok": false, "error": error.into()}))
}

pub(super) async fn model_load(Json(req): Json<ModelLoadRequest>) -> (StatusCode, Json<Value>) {
    let env = tokio::task::spawn_blocking(ProviderEnv::from_process)
        .await
        .unwrap_or_default();
    match start(&env, shared(), req.route.trim()).await {
        Ok(body) => (StatusCode::ACCEPTED, Json(body)),
        Err((status, body)) => (status, Json(body)),
    }
}

/// Endpoints with a preload under way, by Ollama root, and the model each
/// is loading.
fn loading() -> &'static Mutex<HashMap<String, String>> {
    static LOADING: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    LOADING.get_or_init(Mutex::default)
}

/// Holds an endpoint's load slot; dropping it frees the slot.
struct Slot(String);

impl Slot {
    /// Claim `root` for `model`, or name the model already loading there.
    fn claim(root: &str, model: &str) -> Result<Self, String> {
        let mut loading = loading().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(busy) = loading.get(root) {
            return Err(busy.clone());
        }
        loading.insert(root.to_string(), model.to_string());
        Ok(Self(root.to_string()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        loading()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

/// Where a route loads: the endpoint's discovery source, its Ollama root
/// (the base without `/v1`), the model id Ollama knows it by, and the name
/// the reply gives the endpoint.
struct Target {
    source: LocalModelSource,
    root: String,
    model: String,
    endpoint: String,
    must_answer_ollama_api: bool,
}

fn hosted_or_other_provider(provider: &str) -> bool {
    [
        ProviderId::DeepSeek,
        ProviderId::OpenAi,
        ProviderId::OpenAiCodex,
        ProviderId::OpenAiChatGpt,
        ProviderId::Anthropic,
        ProviderId::ClaudeCode,
        ProviderId::MiniMax,
        ProviderId::Kimi,
        ProviderId::KimiCoding,
        ProviderId::Glm,
        ProviderId::Google,
        ProviderId::Xai,
        ProviderId::Grok,
        ProviderId::Cursor,
        ProviderId::Antigravity,
        ProviderId::OpenAiCompatible,
        ProviderId::LlamaCpp,
    ]
    .iter()
    .any(|known| known.as_str() == provider)
}

fn resolve(env: &ProviderEnv, route: &str) -> Result<Target, Refusal> {
    let unknown = || {
        refuse(
            StatusCode::NOT_FOUND,
            format!("unknown model route `{route}`"),
        )
    };
    let (provider, id) = route.split_once('/').ok_or_else(unknown)?;
    let (source, model, endpoint, must_answer_ollama_api) = match provider {
        "ollama" => {
            let source = ocean_providers::local_model_sources(env)
                .into_iter()
                .find(|source| source.provider == ProviderId::Ollama)
                .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no Ollama endpoint is configured"))?;
            (source, id.to_string(), "local".to_string(), false)
        }
        "mesh" => {
            let (model, name) = id.rsplit_once('@').ok_or_else(unknown)?;
            let peer = ocean_providers::mesh_peers(env)
                .into_iter()
                .find(|peer| peer.name == name)
                .ok_or_else(unknown)?;
            let source = LocalModelSource {
                provider: ProviderId::Mesh,
                base_url: peer.base_url,
                bearer: None,
            };
            (source, model.to_string(), peer.name, true)
        }
        other if hosted_or_other_provider(other) => {
            return Err(refuse(StatusCode::BAD_REQUEST, NOT_OLLAMA));
        }
        _ => return Err(unknown()),
    };
    if model.is_empty() {
        return Err(unknown());
    }
    let root = source
        .base_url
        .trim()
        .trim_end_matches('/')
        .strip_suffix("/v1")
        .ok_or_else(|| refuse(StatusCode::BAD_REQUEST, NOT_OLLAMA))?
        .to_string();
    Ok(Target {
        source,
        root,
        model,
        endpoint,
        must_answer_ollama_api,
    })
}

async fn get_json(
    client: &reqwest::Client,
    url: String,
    bearer: Option<&str>,
) -> Result<Value, String> {
    let mut request = client.get(url).timeout(PROBE_TIMEOUT);
    if let Some(bearer) = bearer {
        request = request.bearer_auth(bearer);
    }
    request
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|error| error.to_string())?
        .json()
        .await
        .map_err(|error| error.to_string())
}

/// The error Ollama put in a failed response body, else the body itself.
fn ollama_error(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|body| body["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| body.trim().chars().take(500).collect())
}

/// Validate `route`, claim its endpoint, read what is loaded there and start
/// the preload in the background. The `Ok` body is the 202 reply.
async fn start(
    env: &ProviderEnv,
    discovery: &'static LocalModelDiscovery,
    route: &str,
) -> Result<Value, Refusal> {
    let target = {
        let (env, route) = (env.clone(), route.to_string());
        tokio::task::spawn_blocking(move || resolve(&env, &route))
            .await
            .map_err(|error| refuse(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))??
    };
    let unknown = || {
        refuse(
            StatusCode::NOT_FOUND,
            format!("unknown model route `{route}`"),
        )
    };

    // The route must be one the picker shows: the endpoint answers and lists
    // the model.
    let listed = discovery
        .discovered(std::slice::from_ref(&target.source))
        .await
        .pop()
        .ok_or_else(|| {
            refuse(
                StatusCode::BAD_GATEWAY,
                format!("the {} endpoint did not answer", target.endpoint),
            )
        })?;
    if !listed.models.contains(&target.model) {
        return Err(unknown());
    }

    let client = reqwest::Client::new();
    let bearer = target.source.bearer.as_ref().map(|secret| secret.expose());
    if target.must_answer_ollama_api
        && get_json(&client, format!("{}/api/tags", target.root), bearer)
            .await
            .is_err()
    {
        return Err(refuse(StatusCode::BAD_REQUEST, NOT_OLLAMA));
    }

    let slot = Slot::claim(&target.root, &target.model).map_err(|busy| {
        (
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "error": format!(
                    "the {} endpoint is already loading `{busy}`", target.endpoint
                ),
                "state": "loading",
                "endpoint": target.endpoint,
                "loading": busy,
            }),
        )
    })?;
    let ps = get_json(&client, format!("{}/api/ps", target.root), bearer)
        .await
        .map_err(|error| {
            refuse(
                StatusCode::BAD_GATEWAY,
                format!(
                    "could not read what the {} endpoint has loaded: {error}",
                    target.endpoint
                ),
            )
        })?;
    let loaded_before: Vec<String> = ps["models"]
        .as_array()
        .map(|models| {
            models
                .iter()
                .filter_map(|entry| entry["name"].as_str().or_else(|| entry["model"].as_str()))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let reply = json!({
        "ok": true,
        "state": "loading",
        "endpoint": target.endpoint,
        "loaded_before": loaded_before,
    });
    let bearer = bearer.map(str::to_owned);
    tokio::spawn(async move {
        let _slot = slot;
        // No prompt, and `keep_alive` unset so the server's default applies.
        let mut request = client
            .post(format!("{}/api/generate", target.root))
            .timeout(PRELOAD_TIMEOUT)
            .json(&json!({"model": target.model}));
        if let Some(bearer) = bearer {
            request = request.bearer_auth(bearer);
        }
        match request.send().await {
            Ok(response) if response.status().is_success() => {
                tracing::info!(
                    endpoint = %target.endpoint,
                    model = %target.model,
                    "model preloaded"
                );
            }
            Ok(response) => {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                tracing::warn!(
                    endpoint = %target.endpoint,
                    model = %target.model,
                    %status,
                    error = %ollama_error(&body),
                    "model preload failed"
                );
            }
            Err(error) => tracing::warn!(
                endpoint = %target.endpoint,
                model = %target.model,
                %error,
                "model preload failed"
            ),
        }
        // Success or not, the next listing should say what is loaded now.
        discovery.refresh_now(&target.source).await;
    });
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_model_discovery::tests::{studio_endpoint, StubEndpoint};
    use std::sync::atomic::Ordering;

    const LOADED: &str = "mimo-v2.6:9b-nvfp4";
    const WANTED: &str = "qwen4-uncensored:35b-a3b-q4km";

    fn discovery() -> &'static LocalModelDiscovery {
        Box::leak(Box::new(LocalModelDiscovery::new(
            Duration::from_secs(60),
            Duration::from_secs(5),
            Duration::from_secs(300),
        )))
    }

    fn env(vars: &[(&str, String)]) -> ProviderEnv {
        let mut env = ProviderEnv::default();
        for (name, value) in vars {
            env.vars.insert((*name).into(), value.clone());
        }
        env
    }

    fn local_env(stub: &StubEndpoint) -> ProviderEnv {
        env(&[("OCEAN_OLLAMA_BASE_URL", stub.base_url.clone())])
    }

    fn mesh_env(stub: &StubEndpoint) -> ProviderEnv {
        env(&[(
            ocean_providers::MESH_PEERS_ENV,
            format!("studio={}", stub.base_url),
        )])
    }

    async fn studio_running(model: &str) -> StubEndpoint {
        let stub = studio_endpoint().await;
        *stub.running.lock().unwrap() = Some(json!({"models": [{"name": model}]}));
        stub
    }

    fn root(stub: &StubEndpoint) -> String {
        stub.base_url.trim_end_matches("/v1").to_string()
    }

    /// Wait until the endpoint has no preload under way.
    async fn finished(stub: &StubEndpoint) {
        let root = root(stub);
        for _ in 0..200 {
            if !loading().lock().unwrap().contains_key(&root) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("preload did not finish");
    }

    /// What the cached listing says about `model`'s loaded state, without
    /// refreshing it.
    async fn loaded(
        discovery: &LocalModelDiscovery,
        source: &LocalModelSource,
        model: &str,
    ) -> Option<bool> {
        discovery
            .discovered(std::slice::from_ref(source))
            .await
            .pop()
            .and_then(|found| found.local[model].loaded)
    }

    async fn refused(
        env: &ProviderEnv,
        discovery: &'static LocalModelDiscovery,
        route: &str,
    ) -> (StatusCode, Value) {
        start(env, discovery, route).await.unwrap_err()
    }

    #[tokio::test]
    async fn a_local_load_reports_what_is_loaded_then_preloads_and_refreshes() {
        let stub = studio_running(LOADED).await;
        let env = local_env(&stub);
        let discovery = discovery();
        let source = resolve(&env, &format!("ollama/{WANTED}")).unwrap().source;
        // The cache holds the state from before the load.
        assert_eq!(loaded(discovery, &source, WANTED).await, Some(false));

        let reply = start(&env, discovery, &format!("ollama/{WANTED}"))
            .await
            .unwrap();
        assert_eq!(
            reply,
            json!({
                "ok": true,
                "state": "loading",
                "endpoint": "local",
                "loaded_before": [LOADED],
            })
        );
        finished(&stub).await;

        // Ollama's preload: the model and nothing else.
        assert_eq!(
            *stub.generate.requests.lock().unwrap(),
            vec![json!({"model": WANTED})]
        );
        assert_eq!(loaded(discovery, &source, WANTED).await, Some(true));
        assert_eq!(loaded(discovery, &source, LOADED).await, Some(false));
    }

    #[tokio::test]
    async fn a_mesh_peer_load_names_the_peer_and_preloads_there() {
        let stub = studio_running(LOADED).await;
        let env = mesh_env(&stub);
        let discovery = discovery();
        let route = format!("mesh/{WANTED}@studio");
        let source = resolve(&env, &route).unwrap().source;
        assert_eq!(loaded(discovery, &source, WANTED).await, Some(false));

        let reply = start(&env, discovery, &route).await.unwrap();
        assert_eq!(reply["endpoint"], "studio");
        assert_eq!(reply["loaded_before"], json!([LOADED]));
        finished(&stub).await;

        assert_eq!(
            *stub.generate.requests.lock().unwrap(),
            vec![json!({"model": WANTED})]
        );
        assert_eq!(loaded(discovery, &source, WANTED).await, Some(true));
    }

    #[tokio::test]
    async fn only_ollama_endpoints_load() {
        let discovery = discovery();
        let ollama = studio_endpoint().await;

        // A hosted route and the other local providers.
        let env = local_env(&ollama);
        for route in ["openai/gpt-5", "anthropic/claude-4", "llama-cpp/model"] {
            let (status, body) = refused(&env, discovery, route).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{route}");
            assert_eq!(body["error"], NOT_OLLAMA, "{route}");
        }

        // A mesh peer whose base does not answer Ollama's native API.
        let relay = crate::local_model_discovery::tests::stub_endpoint(
            &["qwen3.8:27b-nvfp4"],
            Some(&[("qwen3.8:27b-nvfp4", &["tools"])]),
        )
        .await;
        let env = mesh_env(&relay);
        let (status, body) = refused(&env, discovery, "mesh/qwen3.8:27b-nvfp4@studio").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], NOT_OLLAMA);
        assert!(relay.generate.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_unknown_route_is_not_found() {
        let discovery = discovery();
        let stub = studio_endpoint().await;
        let env = env(&[
            ("OCEAN_OLLAMA_BASE_URL", stub.base_url.clone()),
            (
                ocean_providers::MESH_PEERS_ENV,
                format!("studio={}", stub.base_url),
            ),
        ]);
        for route in [
            "ollama/no-such-model:latest",
            "mesh/no-such-model:latest@studio",
            &format!("mesh/{WANTED}@elsewhere"),
            &format!("mesh/{WANTED}"),
            "no-such-provider/model",
            "nothing",
        ] {
            let (status, _) = refused(&env, discovery, route).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{route}");
        }
        // An embedding model is listed by the endpoint but is not a picker route.
        let (status, _) = refused(&env, discovery, "ollama/embeddinggemma-2:740m").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // No Ollama endpoint configured at all.
        let (status, _) = refused(&ProviderEnv::default(), discovery, "ollama/x").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(stub.generate.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_second_load_on_the_same_endpoint_is_a_conflict_until_the_first_ends() {
        let stub = studio_running(LOADED).await;
        stub.generate.hold.store(true, Ordering::SeqCst);
        let env = local_env(&stub);
        let discovery = discovery();

        start(&env, discovery, &format!("ollama/{WANTED}"))
            .await
            .unwrap();
        let (status, body) = refused(&env, discovery, "ollama/glm-4.7-flash-heretic:q4-k-m").await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["loading"], WANTED);
        assert!(body["error"].as_str().unwrap().contains(WANTED));
        // The same model is refused as well, and nothing else was sent.
        let (status, _) = refused(&env, discovery, &format!("ollama/{WANTED}")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(stub.generate.requests.lock().unwrap().len(), 1);

        stub.generate.release.notify_one();
        finished(&stub).await;
        stub.generate.hold.store(false, Ordering::SeqCst);
        let reply = start(&env, discovery, "ollama/glm-4.7-flash-heretic:q4-k-m")
            .await
            .unwrap();
        assert_eq!(reply["loaded_before"], json!([WANTED]));
        finished(&stub).await;
    }

    #[tokio::test]
    async fn a_failed_preload_leaves_the_model_not_loaded() {
        let stub = studio_running(LOADED).await;
        *stub.generate.error.lock().unwrap() =
            Some("model requires more system memory than is available".into());
        let env = local_env(&stub);
        let discovery = discovery();
        let source = resolve(&env, &format!("ollama/{WANTED}")).unwrap().source;

        start(&env, discovery, &format!("ollama/{WANTED}"))
            .await
            .unwrap();
        finished(&stub).await;

        assert_eq!(stub.generate.requests.lock().unwrap().len(), 1);
        assert_eq!(loaded(discovery, &source, WANTED).await, Some(false));
        assert_eq!(loaded(discovery, &source, LOADED).await, Some(true));
        assert_eq!(
            ollama_error(r#"{"error":"model requires more system memory"}"#),
            "model requires more system memory"
        );
    }

    #[tokio::test]
    async fn an_endpoint_that_does_not_answer_is_a_bad_gateway() {
        let stub = studio_endpoint().await;
        let env = local_env(&stub);
        stub.stop();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (status, _) = refused(&env, discovery(), &format!("ollama/{WANTED}")).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
    }
}
