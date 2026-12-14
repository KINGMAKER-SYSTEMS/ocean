//! Human-menu-only local Ollama preloading; never changes model selection.
use axum::{
    extract::{FromRef, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use ocean_providers::{LocalModelSource, ProviderEnv, ProviderId};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tracing::instrument::WithSubscriber;

use super::{
    model_pull::safe_error, room_agent_authority::ApiError, room_operator::OperatorIdentity,
    AppState,
};

impl FromRef<AppState> for Arc<OperatorIdentity> {
    fn from_ref(state: &AppState) -> Self {
        state.room_operator.clone()
    }
}

const ONLY_OLLAMA: &str = "loading is only supported for Ollama models";
type Failure = (StatusCode, Json<Value>);

// Key by the parsed generate URL, matching reqwest normalization across aliases.
fn loading() -> &'static Mutex<HashMap<reqwest::Url, String>> {
    static LOADING: OnceLock<Mutex<HashMap<reqwest::Url, String>>> = OnceLock::new();
    LOADING.get_or_init(|| Mutex::new(HashMap::new()))
}

struct Slot(reqwest::Url);

impl Slot {
    fn claim(root: &str, model: &str) -> Result<Self, String> {
        let url = reqwest::Url::parse(&format!("{root}/api/generate"))
            .expect("Ollama root was validated during endpoint resolution");
        let mut loading = loading().lock().unwrap();
        if let Some(model) = loading.get(&url) {
            return Err(model.clone());
        }
        loading.insert(url.clone(), model.to_string());
        Ok(Self(url))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        loading().lock().unwrap().remove(&self.0);
    }
}

#[derive(Deserialize)]
pub(super) struct LoadRequest {
    route: String,
}

fn failure(status: StatusCode, error: &str) -> Failure {
    (status, Json(json!({"ok": false, "error": error})))
}

struct Endpoint {
    source: LocalModelSource,
    related_sources: Vec<LocalModelSource>,
    root: String,
    model: String,
    /// `local`, or the configured mesh peer name.
    name: String,
    /// Mesh peers are probed for Ollama before any listing is trusted.
    probe: bool,
}

fn valid_model(model: &str) -> bool {
    !(model.is_empty()
        || model.trim() != model
        || model.chars().any(char::is_whitespace)
        || model.starts_with('/')
        || model.ends_with('/')
        || model.contains("//")
        || model.contains(['?', '#']))
}

fn endpoint(
    source: LocalModelSource,
    model: &str,
    name: &str,
    probe: bool,
) -> Result<Endpoint, Failure> {
    let base = source.base_url.trim().trim_end_matches('/');
    let root = base
        .strip_suffix("/v1")
        .ok_or_else(|| failure(StatusCode::BAD_REQUEST, ONLY_OLLAMA))?
        .to_string();
    let url =
        reqwest::Url::parse(&root).map_err(|_| failure(StatusCode::BAD_REQUEST, ONLY_OLLAMA))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(failure(StatusCode::BAD_REQUEST, ONLY_OLLAMA));
    }
    Ok(Endpoint {
        source,
        related_sources: Vec::new(),
        root,
        model: model.to_string(),
        name: name.to_string(),
        probe,
    })
}

// `mesh/<model>@<peer>` names only a configured peer; callers never supply URLs.
fn resolve_mesh(env: &ProviderEnv, spec: &str) -> Result<Endpoint, Failure> {
    let unknown = || failure(StatusCode::NOT_FOUND, "unknown mesh model");
    let (model, name) = spec.rsplit_once('@').ok_or_else(unknown)?;
    if !valid_model(model) {
        return Err(unknown());
    }
    let peer = ocean_providers::mesh_peers(env)
        .into_iter()
        .find(|peer| peer.name == name)
        .ok_or_else(unknown)?;
    let source = LocalModelSource {
        provider: ProviderId::Mesh,
        base_url: peer.base_url,
        bearer: None,
    };
    endpoint(source, model, &peer.name, true)
}

fn resolve_route(env: &ProviderEnv, route: &str) -> Result<Endpoint, Failure> {
    if let Some(spec) = route.strip_prefix("mesh/") {
        return resolve_mesh(env, spec);
    }
    if route == "ollama" {
        return Err(failure(StatusCode::NOT_FOUND, "unknown Ollama model"));
    }
    let Some(model) = route.strip_prefix("ollama/") else {
        return Err(failure(StatusCode::BAD_REQUEST, ONLY_OLLAMA));
    };
    if !valid_model(model) {
        return Err(failure(StatusCode::NOT_FOUND, "unknown Ollama model"));
    }
    let source = ocean_providers::local_model_sources(env)
        .into_iter()
        .find(|source| source.provider == ProviderId::Ollama)
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "no configured Ollama endpoint"))?;
    endpoint(source, model, "local", false)
}

// Discovery caches provider/base-URL pairs separately, even when admission
// treats them as one server. Capture all configured aliases from the same env.
fn resolve(env: &ProviderEnv, route: &str) -> Result<Endpoint, Failure> {
    let mut target = resolve_route(env, route)?;
    let generate = reqwest::Url::parse(&format!("{}/api/generate", target.root)).unwrap();
    target.related_sources = ocean_providers::local_model_sources(env)
        .into_iter()
        .filter(|source| {
            source.provider != target.source.provider || source.base_url != target.source.base_url
        })
        .filter_map(|source| endpoint(source, &target.model, "", false).ok())
        .filter(|alias| {
            reqwest::Url::parse(&format!("{}/api/generate", alias.root)).as_ref() == Ok(&generate)
        })
        .map(|alias| alias.source)
        .collect();
    Ok(target)
}

fn request(
    client: &reqwest::Client,
    endpoint: &Endpoint,
    path: &str,
    post: bool,
) -> reqwest::RequestBuilder {
    let url = format!("{}{path}", endpoint.root);
    let request = if post {
        client.post(url)
    } else {
        client.get(url)
    };
    match &endpoint.source.bearer {
        Some(bearer) => request.bearer_auth(bearer.expose()),
        None => request,
    }
}

async fn fetch_array(
    client: &reqwest::Client,
    endpoint: &Endpoint,
    path: &str,
    field: &str,
) -> Option<Vec<Value>> {
    let response = request(client, endpoint, path, false)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body: Value = response.json().await.ok()?;
    body[field].as_array().cloned()
}

async fn read_listing(
    client: &reqwest::Client,
    endpoint: &Endpoint,
    path: &str,
    field: &str,
) -> Result<Vec<Value>, Failure> {
    fetch_array(client, endpoint, path, field)
        .await
        .ok_or_else(|| failure(StatusCode::BAD_GATEWAY, "Ollama listing unavailable"))
}

async fn start(client: reqwest::Client, endpoint: Endpoint) -> Result<Response, Failure> {
    // An unreachable or non-Ollama peer is the same 400; only later failures are 502.
    let mut tagged = Vec::new();
    if endpoint.probe {
        match fetch_array(&client, &endpoint, "/api/tags", "models").await {
            Some(tags) => tagged = tags,
            None => return Err(failure(StatusCode::BAD_REQUEST, ONLY_OLLAMA)),
        }
    }
    let models = read_listing(&client, &endpoint, "/v1/models", "data").await?;
    if models
        .iter()
        .any(|model| model["id"].as_str().is_none_or(|id| id.trim().is_empty()))
    {
        return Err(failure(
            StatusCode::BAD_GATEWAY,
            "Ollama listing unavailable",
        ));
    }
    if tagged.iter().any(|tag| {
        ["name", "model"].into_iter().all(|field| {
            tag[field]
                .as_str()
                .is_none_or(|name| name.trim().is_empty())
        })
    }) {
        return Err(failure(
            StatusCode::BAD_GATEWAY,
            "Ollama listing unavailable",
        ));
    }
    // Native tags also admit aliases that `/v1/models` omits but discovery routes.
    let listed = models
        .iter()
        .any(|model| model["id"].as_str() == Some(&endpoint.model))
        || tagged.iter().any(|tag| {
            ["name", "model"]
                .into_iter()
                .any(|field| tag[field].as_str() == Some(&endpoint.model))
        });
    if !listed {
        return Err(failure(StatusCode::NOT_FOUND, "unknown Ollama model"));
    }
    let slot = Slot::claim(&endpoint.root, &endpoint.model).map_err(|model| {
        (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "error": format!("the {} endpoint is already loading `{model}`", endpoint.name),
                "state": "loading", "endpoint": endpoint.name, "loading": model
            })),
        )
    })?;
    let running = read_listing(&client, &endpoint, "/api/ps", "models").await?;
    let loaded_before: Vec<_> = running
        .iter()
        .map(|model| {
            ["name", "model"]
                .into_iter()
                .filter_map(|field| model[field].as_str())
                .find(|name| !name.trim().is_empty())
                .ok_or_else(|| failure(StatusCode::BAD_GATEWAY, "Ollama listing unavailable"))
        })
        .collect::<Result<_, _>>()?;
    let name = endpoint.name.clone();
    tokio::spawn(
        async move {
            let _slot = slot;
            let result = preload(&client, &endpoint).await;
            refresh_sources(std::iter::once(endpoint.source).chain(endpoint.related_sources)).await;
            match result {
                Ok(()) => tracing::info!("Ollama preload completed"),
                Err(error) => tracing::warn!(error = %safe_error(&error), "Ollama preload failed"),
            }
        }
        .with_current_subscriber(),
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "ok": true, "state": "loading", "endpoint": name, "loaded_before": loaded_before
        })),
    )
        .into_response())
}

// Hold the preload slot until every distinct cache entry has been attempted,
// without making slow aliases add their entire refresh budgets serially.
async fn refresh_sources(sources: impl IntoIterator<Item = LocalModelSource>) {
    let mut seen = HashSet::new();
    let mut refreshes = tokio::task::JoinSet::new();
    for source in sources {
        if !seen.insert(super::local_model_discovery::key(&source)) {
            continue;
        }
        if refreshes.len() == 4 {
            let _ = refreshes.join_next().await;
        }
        refreshes.spawn(async move {
            super::local_model_discovery::shared()
                .refresh_now(&source)
                .await;
        });
    }
    while refreshes.join_next().await.is_some() {}
}

// Parse every frame, including frames after `done`, so errors cannot look successful.
pub(super) fn completion(text: &str) -> Result<(), String> {
    let mut done = false;
    for frame in serde_json::Deserializer::from_str(text).into_iter::<Value>() {
        let frame = frame.map_err(|_| "invalid Ollama completion".to_string())?;
        if let Some(error) = frame.get("error") {
            return Err(safe_error(
                error.as_str().unwrap_or("Ollama returned an error"),
            ));
        }
        done |= frame["done"].as_bool() == Some(true);
    }
    if done {
        Ok(())
    } else {
        Err("Ollama did not report completion".into())
    }
}

async fn preload(client: &reqwest::Client, endpoint: &Endpoint) -> Result<(), String> {
    let mut response = request(client, endpoint, "/api/generate", true)
        .timeout(Duration::from_secs(30 * 60))
        .json(&json!({"model": endpoint.model}))
        .send()
        .await
        .map_err(|error| safe_error(&error.to_string()))?;
    let status = response.status();
    // Preload responses should be tiny. Bound both success and error bodies.
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| safe_error(&error.to_string()))?
    {
        if bytes.len() + chunk.len() > 64 * 1024 {
            return Err("Ollama response too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&bytes);
    if !status.is_success() {
        return Err(format!("Ollama HTTP {status}: {}", safe_error(&text)));
    }
    completion(&text)
}

pub(super) async fn model_load(
    State(operator): State<Arc<OperatorIdentity>>,
    headers: HeaderMap,
    Json(body): Json<LoadRequest>,
) -> Result<Response, Failure> {
    operator
        .authorize(&headers)
        .map_err(|error| ApiError::from(error).response())?;
    let env = tokio::task::spawn_blocking(ProviderEnv::from_process)
        .await
        .unwrap_or_default();
    let endpoint = resolve(&env, &body.route)?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| failure(StatusCode::BAD_GATEWAY, "Ollama client unavailable"))?;
    start(client, endpoint).await
}

#[cfg(test)]
#[path = "../tests/model_load/mesh.rs"]
mod mesh_tests;
#[cfg(test)]
#[path = "../tests/model_load/local.rs"]
mod tests;
