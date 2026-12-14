//! Resolve a configured Ollama endpoint for a future model pull.

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use ocean_providers::{LocalModelSource, ProviderEnv, ProviderId};
use serde_json::{json, Value};
use std::time::Duration;

/// Time allowed for the native tags probe, including the response body.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Where a pull goes: its name in requests and replies, its OpenAI-compatible
/// source (for the discovery refresh) and its Ollama native root.
#[derive(Debug, Clone)]
pub(super) struct PullEndpoint {
    pub(super) name: String,
    pub(super) source: LocalModelSource,
    pub(super) root: String,
}

/// Why a configured endpoint could not be resolved.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refusal {
    pub(super) status: StatusCode,
    pub(super) error: String,
}

impl Refusal {
    fn new(status: StatusCode, error: impl Into<String>) -> Self {
        Self {
            status,
            error: error.into(),
        }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"ok": false, "error": self.error}))).into_response()
    }
}

/// Resolve a named discovery source and confirm its native Ollama API.
pub(super) async fn resolve_endpoint(
    client: &reqwest::Client,
    env: &ProviderEnv,
    name: &str,
) -> Result<PullEndpoint, Refusal> {
    let not_ollama = || {
        Refusal::new(
            StatusCode::BAD_REQUEST,
            "pulling is only supported for Ollama endpoints",
        )
    };
    let source = if name == "local" {
        ocean_providers::local_model_sources(env)
            .into_iter()
            .find(|source| source.provider == ProviderId::Ollama)
            .ok_or_else(|| {
                Refusal::new(
                    StatusCode::BAD_REQUEST,
                    "this machine has no Ollama configured (set OCEAN_OLLAMA_BASE_URL)",
                )
            })?
    } else {
        let peer = ocean_providers::mesh_peers(env)
            .into_iter()
            .find(|peer| peer.name == name)
            .ok_or_else(|| {
                Refusal::new(
                    StatusCode::NOT_FOUND,
                    "no configured mesh peer with that name",
                )
            })?;
        LocalModelSource {
            provider: ProviderId::Mesh,
            base_url: peer.base_url,
            bearer: None,
        }
    };
    let base = source.base_url.trim().trim_end_matches('/');
    let root = base.strip_suffix("/v1").ok_or_else(not_ollama)?.to_string();
    let tags_url = reqwest::Url::parse(&format!("{root}/api/tags")).map_err(|_| not_ollama())?;
    if tags_url.query().is_some() || tags_url.fragment().is_some() {
        return Err(not_ollama());
    }
    let response = client
        .get(tags_url.clone())
        .timeout(PROBE_TIMEOUT)
        .send()
        .await
        .map_err(|_| not_ollama())?;
    if !response.status().is_success() || response.url() != &tags_url {
        return Err(not_ollama());
    }
    if !response
        .json::<Value>()
        .await
        .is_ok_and(|tags| tags["models"].is_array())
    {
        return Err(not_ollama());
    }
    Ok(PullEndpoint {
        name: name.to_string(),
        source,
        root,
    })
}

#[cfg(test)]
#[path = "../tests/model_pull/endpoint.rs"]
mod tests;
