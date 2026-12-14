//! Background download jobs, and their long-context copies, for configured
//! Ollama endpoints.

use axum::{
    extract::Path,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use ocean_protocol::local_context::{configured_ollama_context, token_count};
use ocean_providers::{LocalModelSource, ProviderEnv, ProviderId};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use super::local_model_discovery::LocalModelDiscovery;

const KEEP_JOBS_FOR: Duration = Duration::from_secs(60 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PULL_LINE: usize = 64 * 1024;
const NO_TOOLS_WARNING: &str = "this model can't call tools, so Ocean won't list it";

/// Time allowed for the native tags probe, including the response body.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// `/api/create` of a copy: the weights are already on disk.
const CREATE_TIMEOUT: Duration = Duration::from_secs(600);
/// Suffix of the copy that serves the long context.
const LONG_CONTEXT_TAG: &str = "long-context";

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

/// Find native Ollama peers in configuration order, including empty servers.
pub(super) async fn pull_peers(env: &ProviderEnv) -> Vec<String> {
    let mut probes = tokio::task::JoinSet::new();
    for (order, peer) in ocean_providers::mesh_peers(env).into_iter().enumerate() {
        let client = shared().client.clone();
        let env = env.clone();
        probes.spawn(async move {
            resolve_endpoint(&client, &env, &peer.name)
                .await
                .ok()
                .map(|endpoint| (order, endpoint.name))
        });
    }
    let mut peers = Vec::new();
    while let Some(result) = probes.join_next().await {
        if let Ok(Some(peer)) = result {
            peers.push(peer);
        }
    }
    peers.sort_unstable();
    peers.into_iter().map(|(_, name)| name).collect()
}

/// What the caller asked for in `context`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WantedContext {
    Max,
    Tokens(u32),
}

/// A job as `GET /v1/models/pull/<id>` reports it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(super) struct JobView {
    pub(super) state: JobState,
    pub(super) endpoint: String,
    pub(super) completed_bytes: u64,
    pub(super) total_bytes: u64,
    pub(super) model: String,
    pub(super) long_context_model: Option<String>,
    pub(super) tools: Option<bool>,
    pub(super) context_tokens: Option<u32>,
    pub(super) warning: Option<String>,
    pub(super) error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum JobState {
    Pulling,
    Creating,
    Done,
    Failed,
}

impl JobState {
    fn running(self) -> bool {
        matches!(self, Self::Pulling | Self::Creating)
    }
}

struct Job {
    endpoint_root: String,
    view: JobView,
    finished_at: Option<Instant>,
}

/// The daemon's pull jobs, in memory.
pub(super) struct PullJobs {
    client: reqwest::Client,
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    keep_for: Duration,
}

/// The daemon's process-wide pull jobs.
fn shared() -> &'static PullJobs {
    static SHARED: OnceLock<PullJobs> = OnceLock::new();
    SHARED.get_or_init(|| PullJobs::new(KEEP_JOBS_FOR))
}

/// `POST /v1/models/pull`.
pub(super) async fn pull_start(Json(body): Json<Value>) -> Result<Response, Refusal> {
    let (endpoint, name, context) = parse_request(&body)?;
    let env = tokio::task::spawn_blocking(ProviderEnv::from_process)
        .await
        .unwrap_or_default();
    shared()
        .start_request(
            &env,
            endpoint,
            name,
            context,
            super::local_model_discovery::shared(),
        )
        .await
}

pub(super) async fn pull_status(Path(id): Path<String>) -> Result<Json<JobView>, Refusal> {
    shared().status(&id)
}

fn parse_request(body: &Value) -> Result<(&str, &str, Option<WantedContext>), Refusal> {
    let bad = |error: &str| Refusal::new(StatusCode::BAD_REQUEST, error);
    let endpoint = body["endpoint"]
        .as_str()
        .map(str::trim)
        .filter(|endpoint| !endpoint.is_empty())
        .ok_or_else(|| bad("endpoint must be \"local\" or a mesh peer's name"))?;
    let name = body["name"]
        .as_str()
        .map(str::trim)
        .filter(|name| {
            !name.is_empty() && !name.chars().any(|c| c.is_whitespace() || c.is_control())
        })
        .ok_or_else(|| bad("name must be an Ollama model name, such as qwen3:8b"))?;
    let context = match &body["context"] {
        Value::Null => None,
        Value::String(text) if text == "max" => Some(WantedContext::Max),
        value => Some(WantedContext::Tokens(token_count(value).ok_or_else(
            || bad("context must be \"max\", a positive number of tokens, or null"),
        )?)),
    };
    Ok((endpoint, name, context))
}

impl PullJobs {
    pub(super) fn new(keep_for: Duration) -> Self {
        Self {
            client: reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default(),
            jobs: Arc::default(),
            keep_for,
        }
    }

    async fn start_request(
        &self,
        env: &ProviderEnv,
        endpoint: &str,
        name: &str,
        context: Option<WantedContext>,
        discovery: &'static LocalModelDiscovery,
    ) -> Result<Response, Refusal> {
        let endpoint = resolve_endpoint(&self.client, env, endpoint).await?;
        let id = self.start(endpoint, name, context, discovery)?;
        Ok((StatusCode::ACCEPTED, Json(json!({"ok": true, "job": id}))).into_response())
    }

    fn status(&self, id: &str) -> Result<Json<JobView>, Refusal> {
        self.view(id)
            .map(Json)
            .ok_or_else(|| Refusal::new(StatusCode::NOT_FOUND, "no pull job with that id"))
    }

    /// Start a pull on `endpoint`, or refuse with 409 while one runs there.
    /// The job refreshes `discovery` for the endpoint when it ends.
    fn start(
        &self,
        endpoint: PullEndpoint,
        name: &str,
        context: Option<WantedContext>,
        discovery: &'static LocalModelDiscovery,
    ) -> Result<String, Refusal> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        {
            let mut jobs = self.jobs.lock().expect("pull jobs poisoned");
            prune(&mut jobs, self.keep_for);
            if let Some(running) = jobs.values().find(|job| {
                job.view.state.running()
                    && (job.view.endpoint == endpoint.name || job.endpoint_root == endpoint.root)
            }) {
                return Err(Refusal::new(
                    StatusCode::CONFLICT,
                    format!(
                        "{} is already pulling {}; wait for it to finish",
                        endpoint.name, running.view.model
                    ),
                ));
            }
            jobs.insert(
                id.clone(),
                Job {
                    endpoint_root: endpoint.root.clone(),
                    view: JobView {
                        state: JobState::Pulling,
                        endpoint: endpoint.name.clone(),
                        completed_bytes: 0,
                        total_bytes: 0,
                        model: name.to_string(),
                        long_context_model: None,
                        tools: None,
                        context_tokens: None,
                        warning: None,
                        error: None,
                    },
                    finished_at: None,
                },
            );
        }
        let run = Run {
            client: self.client.clone(),
            jobs: self.jobs.clone(),
            id: id.clone(),
            endpoint,
            name: name.to_string(),
            context,
        };
        tokio::spawn(async move {
            let outcome = run.pull_and_copy().await;
            discovery.refresh_now(&run.endpoint.source).await;
            run.finish(outcome);
        });
        Ok(id)
    }

    pub(super) fn view(&self, id: &str) -> Option<JobView> {
        let mut jobs = self.jobs.lock().expect("pull jobs poisoned");
        prune(&mut jobs, self.keep_for);
        jobs.get(id).map(|job| job.view.clone())
    }
}

/// Forget jobs that finished more than `keep_for` ago.
fn prune(jobs: &mut HashMap<String, Job>, keep_for: Duration) {
    jobs.retain(|_, job| {
        job.finished_at
            .is_none_or(|finished| finished.elapsed() < keep_for)
    });
}

/// One running job.
struct Run {
    client: reqwest::Client,
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    id: String,
    endpoint: PullEndpoint,
    name: String,
    context: Option<WantedContext>,
}

impl Run {
    fn update(&self, change: impl FnOnce(&mut JobView)) {
        if let Some(job) = self
            .jobs
            .lock()
            .expect("pull jobs poisoned")
            .get_mut(&self.id)
        {
            change(&mut job.view);
        }
    }

    fn finish(&self, outcome: Result<(), String>) {
        let mut jobs = self.jobs.lock().expect("pull jobs poisoned");
        if let Some(job) = jobs.get_mut(&self.id) {
            match outcome {
                Ok(()) => job.view.state = JobState::Done,
                Err(error) => {
                    job.view.state = JobState::Failed;
                    job.view.error = Some(error);
                }
            }
            job.finished_at = Some(Instant::now());
        }
    }

    /// The whole job. `Err` is the plain-words reason it failed.
    async fn pull_and_copy(&self) -> Result<(), String> {
        self.pull().await?;
        let show = self
            .post_json("show", json!({"model": self.name}), LOOKUP_TIMEOUT)
            .await?;
        let tools = show["capabilities"]
            .as_array()
            .is_some_and(|capabilities| capabilities.iter().any(|c| c == "tools"));
        self.update(|view| view.tools = Some(tools));
        if !tools {
            self.update(|view| view.warning = Some(NO_TOOLS_WARNING.into()));
            return Ok(());
        }
        let Some(wanted) = self.context else {
            return Ok(());
        };
        let trained = trained_context(&show);
        let target = match (wanted, trained) {
            (WantedContext::Max, Some(trained)) => trained,
            (WantedContext::Tokens(tokens), Some(trained)) => tokens.min(trained),
            (WantedContext::Tokens(tokens), None) => tokens,
            (WantedContext::Max, None) => {
                self.update(|view| {
                    view.warning = Some(
                        "Ollama did not report this model's trained context, \
                         so no long-context copy was made"
                            .into(),
                    );
                });
                return Ok(());
            }
        };
        if configured_ollama_context(&show).is_some_and(|served| served >= target) {
            return Ok(());
        }
        self.update(|view| {
            view.state = JobState::Creating;
            view.context_tokens = Some(target);
        });
        let copy = self.copy_name(&show).await?;
        let created = self
            .client
            .post(format!("{}/api/create", self.endpoint.root))
            .timeout(CREATE_TIMEOUT)
            .json(&json!({
                "model": copy,
                "from": self.name,
                "parameters": {"num_ctx": target},
                "stream": false,
            }))
            .send()
            .await
            .map_err(|_| self.unreachable())?;
        ollama_ok(created).await?;
        tracing::info!(
            endpoint = %self.endpoint.name,
            model = %self.name,
            copy = %copy,
            num_ctx = target,
            "made a long-context copy of a pulled model"
        );
        self.update(|view| view.long_context_model = Some(copy));
        Ok(())
    }

    /// `<base>:long-context`, or `<base>-2:long-context` and so on when that
    /// name already holds different weights.
    async fn copy_name(&self, show: &Value) -> Result<String, String> {
        let base = copy_base(&self.name);
        let tags = self.get_json("tags").await?;
        let existing: Vec<&str> = tags["models"]
            .as_array()
            .map(|models| models.iter().filter_map(|m| m["name"].as_str()).collect())
            .unwrap_or_default();
        let weights = modelfile_weights(show);
        for attempt in 1.. {
            let candidate = if attempt == 1 {
                format!("{base}:{LONG_CONTEXT_TAG}")
            } else {
                format!("{base}-{attempt}:{LONG_CONTEXT_TAG}")
            };
            if !existing.iter().any(|name| *name == candidate) {
                return Ok(candidate);
            }
            // The same weights: remake the copy in place with the new context.
            let theirs = self
                .post_json("show", json!({"model": candidate}), LOOKUP_TIMEOUT)
                .await
                .ok();
            if weights.is_some() && theirs.as_ref().and_then(modelfile_weights) == weights {
                return Ok(candidate);
            }
        }
        unreachable!("the candidate names never run out")
    }

    async fn post_json(&self, api: &str, body: Value, timeout: Duration) -> Result<Value, String> {
        let response = self
            .client
            .post(format!("{}/api/{api}", self.endpoint.root))
            .timeout(timeout)
            .json(&body)
            .send()
            .await
            .map_err(|_| self.unreachable())?;
        if !response.status().is_success() {
            return Err(ollama_error(response).await);
        }
        response.json().await.map_err(|_| {
            format!(
                "{}'s Ollama sent an answer Ocean can't read",
                self.endpoint.name
            )
        })
    }

    async fn get_json(&self, api: &str) -> Result<Value, String> {
        let response = self
            .client
            .get(format!("{}/api/{api}", self.endpoint.root))
            .timeout(LOOKUP_TIMEOUT)
            .send()
            .await
            .map_err(|_| self.unreachable())?;
        if !response.status().is_success() {
            return Err(ollama_error(response).await);
        }
        response.json().await.map_err(|_| {
            format!(
                "{}'s Ollama sent an answer Ocean can't read",
                self.endpoint.name
            )
        })
    }

    /// `POST /api/pull`, streaming progress into the job.
    async fn pull(&self) -> Result<(), String> {
        let mut response = self
            .client
            .post(format!("{}/api/pull", self.endpoint.root))
            .json(&json!({"model": self.name, "stream": true}))
            .send()
            .await
            .map_err(|_| self.unreachable())?;
        if !response.status().is_success() {
            return Err(ollama_error(response).await);
        }
        // Ollama reports each layer separately; the job sums them.
        let mut layers: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        let mut pending: Vec<u8> = Vec::new();
        let mut succeeded = false;
        loop {
            let chunk = response.chunk().await.map_err(|_| {
                format!(
                    "the connection to {} dropped during the download",
                    self.endpoint.name
                )
            })?;
            let Some(chunk) = chunk else { break };
            for part in chunk.split_inclusive(|byte| *byte == b'\n') {
                if pending.len() + part.len() > MAX_PULL_LINE {
                    return Err("Ollama sent an oversized download progress record".into());
                }
                pending.extend_from_slice(part);
                if part.ends_with(b"\n") {
                    if let Some(done) = self.progress(&pending, &mut layers)? {
                        succeeded = done;
                    }
                    pending.clear();
                }
            }
        }
        if !pending.is_empty() {
            if let Some(done) = self.progress(&pending, &mut layers)? {
                succeeded = done;
            }
        }
        if succeeded {
            Ok(())
        } else {
            Err(format!(
                "{}'s Ollama ended the download without finishing it",
                self.endpoint.name
            ))
        }
    }

    /// Apply one streamed pull line. `Some(true)` when it reports success.
    fn progress(
        &self,
        line: &[u8],
        layers: &mut BTreeMap<String, (u64, u64)>,
    ) -> Result<Option<bool>, String> {
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            return Ok(None);
        };
        if let Some(error) = event["error"].as_str() {
            return Err(safe_error(error));
        }
        if let (Some(digest), Some(total)) = (event["digest"].as_str(), event["total"].as_u64()) {
            let completed = event["completed"].as_u64().unwrap_or(0).min(total);
            let layer = layers.entry(digest.to_string()).or_default();
            *layer = (layer.0.max(completed).min(total), total);
            let (completed, total) =
                layers
                    .values()
                    .fold((0_u64, 0_u64), |(c, t), (layer_c, layer_t)| {
                        (c.saturating_add(*layer_c), t.saturating_add(*layer_t))
                    });
            self.update(|view| {
                view.completed_bytes = completed;
                view.total_bytes = total;
            });
        }
        Ok(Some(event["status"] == "success"))
    }

    fn unreachable(&self) -> String {
        format!("could not reach {}'s Ollama", self.endpoint.name)
    }
}

/// Succeed unless `response` failed or its body carries `{"error": ...}`.
async fn ollama_ok(response: reqwest::Response) -> Result<(), String> {
    if !response.status().is_success() {
        return Err(ollama_error(response).await);
    }
    let text = response.text().await.unwrap_or_default();
    for line in text.lines() {
        if let Ok(event) = serde_json::from_str::<Value>(line) {
            if let Some(error) = event["error"].as_str() {
                return Err(safe_error(error));
            }
        }
    }
    Ok(())
}

/// The trained maximum context: `model_info["<arch>.context_length"]`.
fn trained_context(show: &Value) -> Option<u32> {
    let info = &show["model_info"];
    if let Some(architecture) = info["general.architecture"].as_str() {
        if let Some(context) = token_count(&info[format!("{architecture}.context_length")]) {
            return Some(context);
        }
    }
    info.as_object()?
        .iter()
        .find(|(key, _)| key.ends_with(".context_length"))
        .and_then(|(_, value)| token_count(value))
}

/// The weights a model is made from: the blob its Modelfile's `FROM` names.
fn modelfile_weights(show: &Value) -> Option<String> {
    show["modelfile"].as_str()?.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("FROM ")?.trim();
        (!rest.is_empty()).then(|| rest.to_string())
    })
}

/// The copy's base name: the pulled name before its tag, without any
/// `hf.co/<org>/` prefix, in lower case (`qwen4-uncensored:long-context`).
fn copy_base(name: &str) -> String {
    let name = name
        .strip_prefix("hf.co/")
        .or_else(|| name.strip_prefix("huggingface.co/"))
        .map_or(name, |rest| {
            rest.split_once('/').map_or(rest, |(_, repo)| repo)
        });
    let last_slash = name.rfind('/').map_or(0, |at| at + 1);
    let base = match name[last_slash..].rfind(':') {
        Some(colon) => &name[..last_slash + colon],
        None => name,
    };
    base.to_ascii_lowercase()
}

/// Ollama's error text from a failed response, in its own words.
async fn ollama_error(mut response: reqwest::Response) -> String {
    let fallback = format!("Ollama answered {}", response.status());
    let read_body = async {
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > MAX_PULL_LINE {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        String::from_utf8(body).ok()
    };
    let Ok(Some(text)) = tokio::time::timeout(LOOKUP_TIMEOUT, read_body).await else {
        return fallback;
    };
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|body| body["error"].as_str().map(safe_error))
        .or_else(|| {
            let text = text.trim();
            (!text.is_empty()).then(|| safe_error(text))
        })
        .unwrap_or(fallback)
}

/// Keep Ollama's explanation while removing credentials before storing it.
pub(super) fn safe_error(error: &str) -> String {
    static REDACT: OnceLock<regex::Regex> = OnceLock::new();
    let redact = REDACT.get_or_init(|| {
        regex::Regex::new(concat!(
            r#"(?i)(://)[^/\s@]+@|([a-z][a-z0-9+.-]*://[^\s"'<>?#]*)[?#][^\s"'<>]*"#,
            r#"|\b(bearer|basic)\s+[^\s"',;]+"#,
            r#"|(["']?\b(?:token|[\w-]*_key|secret|password|signature|(?:set-)?cookie)\b["']?\s*[:=]\s*)"#,
            r#"(?:"[^"]*"|'[^']*'|[^\r\n]+)"#,
            r#"|[a-z0-9_+/=-]{32,}"#,
        )).expect("valid credential pattern")
    });
    // Apply twice so a URL with both userinfo and a query is fully cleaned.
    let replace = |caps: &regex::Captures<'_>| {
        if let Some(url) = caps.get(2) {
            url.as_str().to_string()
        } else if let Some(prefix) = caps.get(1).or_else(|| caps.get(4)) {
            format!("{}[redacted]", prefix.as_str())
        } else {
            "[redacted]".into()
        }
    };
    let clean = redact.replace_all(error, replace);
    redact
        .replace_all(&clean, replace)
        .chars()
        .take(512)
        .collect()
}

#[cfg(test)]
#[path = "../tests/model_pull/download.rs"]
mod download_tests;

#[cfg(test)]
#[path = "../tests/model_pull/copy.rs"]
mod copy_tests;

#[cfg(test)]
#[path = "../tests/model_pull/endpoint.rs"]
mod tests;
