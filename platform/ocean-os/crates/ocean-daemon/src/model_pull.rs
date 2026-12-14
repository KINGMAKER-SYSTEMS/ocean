//! `POST /v1/models/pull`: download an Ollama model onto this machine's
//! Ollama or a mesh peer's, and make its long-context copy (issue #1004).
//!
//! Adding a local model used to mean logging into the machine, running
//! `ollama pull`, hand-making a `:long-context` copy with `num_ctx` (Ollama's
//! OpenAI-compatible API cannot set the context per request) and waiting for
//! discovery to notice. This module does those steps as one background job:
//!
//! 1. `POST <root>/api/pull` (streaming), recording completed and total bytes.
//! 2. `POST <root>/api/show`: the trained maximum context and whether the
//!    model can call tools. A model without tools finishes with a warning,
//!    because discovery only offers tool-capable models.
//! 3. When a context was asked for and the model serves less, `POST
//!    <root>/api/create` makes `<base>:long-context` with `num_ctx` set.
//! 4. The endpoint's discovery listing is refreshed, so `/v1/models` shows the
//!    new model with its context.
//!
//! Only Ollama endpoints are accepted: `local` (this machine's configured
//! Ollama) or a mesh peer whose base answers Ollama's native `/api/tags`.
//! One pull runs per endpoint at a time; jobs are kept in memory for an hour.
//! This is for people in a menu: it is not offered to agents as a tool.

use axum::{
    extract::Path,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use ocean_protocol::local_context::{configured_ollama_context, token_count};
use ocean_providers::{LocalModelSource, ProviderEnv, ProviderId};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::local_model_discovery::LocalModelDiscovery;

/// How long a job is kept after it finishes.
const KEEP_JOBS_FOR: Duration = Duration::from_secs(60 * 60);
/// Connecting to an endpoint; a pull itself may run for many minutes.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// `/api/tags` when checking that an endpoint is Ollama.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// `/api/show` and `/api/tags` during a job.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);
/// `/api/create` of a copy: the weights are already on disk.
const CREATE_TIMEOUT: Duration = Duration::from_secs(600);
/// Suffix of the copy that serves the long context.
const LONG_CONTEXT_TAG: &str = "long-context";
/// The job's warning for a model discovery will not list.
const NO_TOOLS_WARNING: &str = "this model can't call tools, so Ocean won't list it";

/// Where a pull goes: its name in requests and replies, its OpenAI-compatible
/// source (for the discovery refresh) and its Ollama native root.
#[derive(Debug, Clone)]
pub(super) struct PullEndpoint {
    pub(super) name: String,
    pub(super) source: LocalModelSource,
    pub(super) root: String,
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

/// A refusal before any job starts.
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

/// `POST /v1/models/pull`.
pub(super) async fn pull_start(Json(body): Json<Value>) -> Response {
    let env = tokio::task::spawn_blocking(ProviderEnv::from_process)
        .await
        .unwrap_or_default();
    let jobs = shared();
    let started = match parse_request(&body) {
        Ok((endpoint, name, context)) => match resolve_endpoint(&jobs.client, &env, endpoint).await
        {
            Ok(endpoint) => jobs.start(
                endpoint,
                name,
                context,
                super::local_model_discovery::shared(),
            ),
            Err(refusal) => Err(refusal),
        },
        Err(refusal) => Err(refusal),
    };
    match started {
        Ok(id) => (StatusCode::ACCEPTED, Json(json!({"ok": true, "job": id}))).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// `GET /v1/models/pull/<id>`.
pub(super) async fn pull_status(Path(id): Path<String>) -> Response {
    match shared().view(&id) {
        Some(view) => Json(view).into_response(),
        None => Refusal::new(StatusCode::NOT_FOUND, format!("no pull job {id}")).into_response(),
    }
}

/// `(endpoint, model name, wanted context)` from a request body.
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

/// The Ollama endpoint `name` names: `local` or a configured mesh peer whose
/// base answers Ollama's native API.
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
                Refusal::new(StatusCode::NOT_FOUND, format!("no mesh peer named {name}"))
            })?;
        LocalModelSource {
            provider: ProviderId::Mesh,
            base_url: peer.base_url,
            bearer: None,
        }
    };
    let base = source.base_url.trim().trim_end_matches('/');
    let root = base.strip_suffix("/v1").ok_or_else(not_ollama)?.to_string();
    let answers = client
        .get(format!("{root}/api/tags"))
        .timeout(PROBE_TIMEOUT)
        .send()
        .await
        .ok()
        .and_then(|response| response.error_for_status().ok());
    let Some(response) = answers else {
        return Err(not_ollama());
    };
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

impl PullJobs {
    pub(super) fn new(keep_for: Duration) -> Self {
        Self {
            client: reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .build()
                .unwrap_or_default(),
            jobs: Arc::default(),
            keep_for,
        }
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
            if let Some(running) = jobs
                .values()
                .find(|job| job.view.state.running() && job.view.endpoint == endpoint.name)
            {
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
                    view: JobView {
                        state: JobState::Pulling,
                        endpoint: endpoint.name.clone(),
                        completed_bytes: 0,
                        total_bytes: 0,
                        model: name.to_string(),
                        long_context_model: None,
                        tools: None,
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
            run.update(|view| match outcome {
                Ok(()) => view.state = JobState::Done,
                Err(error) => {
                    view.state = JobState::Failed;
                    view.error = Some(error);
                }
            });
            run.finish();
            discovery.refresh_now(&run.endpoint.source).await;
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

    fn finish(&self) {
        if let Some(job) = self
            .jobs
            .lock()
            .expect("pull jobs poisoned")
            .get_mut(&self.id)
        {
            job.finished_at = Some(Instant::now());
        }
    }

    /// The whole job. `Err` is the plain-words reason it failed.
    async fn pull_and_copy(&self) -> Result<(), String> {
        let root = &self.endpoint.root;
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

        self.update(|view| view.state = JobState::Creating);
        let copy = self.copy_name(&show).await?;
        let created = self
            .client
            .post(format!("{root}/api/create"))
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
            pending.extend_from_slice(&chunk);
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                if let Some(done) = self.progress(&line, &mut layers)? {
                    succeeded |= done;
                }
            }
        }
        if !pending.is_empty() {
            if let Some(done) = self.progress(&pending, &mut layers)? {
                succeeded |= done;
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
            return Err(error.to_string());
        }
        if let (Some(digest), Some(total)) = (event["digest"].as_str(), event["total"].as_u64()) {
            let completed = event["completed"].as_u64().unwrap_or(0).min(total);
            let layer = layers.entry(digest.to_string()).or_default();
            *layer = (layer.0.max(completed), total);
            let (completed, total) = layers.values().fold((0, 0), |(c, t), (layer_c, layer_t)| {
                (c + layer_c, t + layer_t)
            });
            self.update(|view| {
                view.completed_bytes = completed;
                view.total_bytes = total;
            });
        }
        Ok(Some(event["status"] == "success"))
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

    fn unreachable(&self) -> String {
        format!("could not reach {}'s Ollama", self.endpoint.name)
    }
}

/// Fail with Ollama's own words unless `response` succeeded. A streamed or
/// unstreamed body may still carry `{"error": ...}`.
async fn ollama_ok(response: reqwest::Response) -> Result<(), String> {
    if !response.status().is_success() {
        return Err(ollama_error(response).await);
    }
    let text = response.text().await.unwrap_or_default();
    for line in text.lines() {
        if let Ok(event) = serde_json::from_str::<Value>(line) {
            if let Some(error) = event["error"].as_str() {
                return Err(error.to_string());
            }
        }
    }
    Ok(())
}

/// Ollama's error text from a failed response, in its own words.
async fn ollama_error(response: reqwest::Response) -> String {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|body| body["error"].as_str().map(str::to_string))
        .or_else(|| {
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_string())
        })
        .unwrap_or_else(|| format!("Ollama answered {status}"))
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        extract::State,
        routing::{get, post},
        Router,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// A model the stub serves: its `/api/show` body and whether it is listed.
    #[derive(Clone)]
    struct StubModel {
        show: Value,
    }

    #[derive(Clone, Default)]
    struct Stub {
        /// Models the stub serves, by name.
        models: Arc<Mutex<BTreeMap<String, StubModel>>>,
        /// What `/api/pull` adds, by name. Missing: "file does not exist".
        registry: Arc<Mutex<BTreeMap<String, StubModel>>>,
        /// `/api/create` bodies received.
        created: Arc<Mutex<Vec<Value>>>,
        list_requests: Arc<AtomicUsize>,
        /// Holds `/api/pull` open until set.
        release: Arc<AtomicBool>,
    }

    fn show(arch: &str, trained: u64, tools: bool, weights: &str) -> Value {
        let mut capabilities = vec!["completion"];
        if tools {
            capabilities.push("tools");
        }
        json!({
            "capabilities": capabilities,
            "model_info": {
                "general.architecture": arch,
                format!("{arch}.context_length"): trained,
            },
            "modelfile": format!("# Modelfile\nFROM {weights}\nTEMPLATE x\n"),
            "parameters": "",
        })
    }

    async fn tags(State(stub): State<Stub>) -> Json<Value> {
        let models = stub.models.lock().unwrap();
        Json(
            json!({"models": models.keys().map(|name| json!({"name": name, "digest": ""})).collect::<Vec<_>>()}),
        )
    }

    async fn listing(State(stub): State<Stub>) -> Json<Value> {
        stub.list_requests.fetch_add(1, Ordering::SeqCst);
        let models = stub.models.lock().unwrap();
        Json(
            json!({"object": "list", "data": models.keys().map(|id| json!({"id": id, "object": "model"})).collect::<Vec<_>>()}),
        )
    }

    async fn show_route(State(stub): State<Stub>, Json(body): Json<Value>) -> Response {
        let name = body["model"].as_str().unwrap_or_default();
        match stub.models.lock().unwrap().get(name) {
            Some(model) => Json(model.show.clone()).into_response(),
            None => (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("model '{name}' not found")})),
            )
                .into_response(),
        }
    }

    async fn pull_route(State(stub): State<Stub>, Json(body): Json<Value>) -> Response {
        let name = body["model"].as_str().unwrap_or_default().to_string();
        let Some(model) = stub.registry.lock().unwrap().get(&name).cloned() else {
            // Ollama streams the failure as a line after a 200.
            let lines = "{\"status\":\"pulling manifest\"}\n{\"error\":\"pull model manifest: file does not exist\"}\n";
            return Response::new(Body::from(lines));
        };
        let release = stub.release.clone();
        let models = stub.models.clone();
        let (lines, stream) = tokio::sync::mpsc::channel::<Result<String, std::io::Error>>(8);
        tokio::spawn(async move {
            let send = |line: String| lines.send(Ok(line));
            let _ = send("{\"status\":\"pulling manifest\"}\n".into()).await;
            let _ = send("{\"status\":\"pulling a\",\"digest\":\"sha256:a\",\"total\":1000,\"completed\":250}\n".into()).await;
            let _ = send("{\"status\":\"pulling b\",\"digest\":\"sha256:b\",\"total\":100,\"completed\":100}\n".into()).await;
            while !release.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let _ = send("{\"status\":\"pulling a\",\"digest\":\"sha256:a\",\"total\":1000,\"completed\":1000}\n".into()).await;
            models.lock().unwrap().insert(name.clone(), model.clone());
            let _ = send("{\"status\":\"success\"}\n".into()).await;
        });
        let stream = tokio_stream::wrappers::ReceiverStream::new(stream);
        Response::new(Body::from_stream(stream))
    }

    async fn create_route(State(stub): State<Stub>, Json(body): Json<Value>) -> Response {
        stub.created.lock().unwrap().push(body.clone());
        let from = body["from"].as_str().unwrap_or_default();
        let Some(mut model) = stub.models.lock().unwrap().get(from).cloned() else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "no such model"})),
            )
                .into_response();
        };
        model.show["parameters"] = json!(format!("num_ctx {}", body["parameters"]["num_ctx"]));
        stub.models
            .lock()
            .unwrap()
            .insert(body["model"].as_str().unwrap().to_string(), model);
        Json(json!({"status": "success"})).into_response()
    }

    async fn stub_ollama(stub: Stub) -> String {
        let app = Router::new()
            .route("/api/tags", get(tags))
            .route("/api/show", post(show_route))
            .route("/api/pull", post(pull_route))
            .route("/api/create", post(create_route))
            .route("/v1/models", get(listing))
            .with_state(stub);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{address}/v1")
    }

    fn endpoint(name: &str, base_url: &str, provider: ProviderId) -> PullEndpoint {
        PullEndpoint {
            name: name.into(),
            source: LocalModelSource {
                provider,
                base_url: base_url.into(),
                bearer: None,
            },
            root: base_url.strip_suffix("/v1").unwrap().into(),
        }
    }

    fn discovery() -> &'static LocalModelDiscovery {
        Box::leak(Box::new(LocalModelDiscovery::new(
            Duration::from_secs(3600),
            Duration::from_secs(3600),
            Duration::from_secs(3600),
        )))
    }

    async fn wait_done(jobs: &PullJobs, id: &str) -> JobView {
        for _ in 0..1000 {
            let view = jobs.view(id).expect("job is kept");
            if !view.state.running() {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("job {id} did not finish");
    }

    #[test]
    fn copy_names_follow_the_existing_convention() {
        assert_eq!(
            copy_base("qwen4-uncensored:35b-a3b-q4km"),
            "qwen4-uncensored"
        );
        assert_eq!(copy_base("Qwen3"), "qwen3");
        assert_eq!(
            copy_base("hf.co/unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF:Q4_K_M"),
            "qwen3-coder-30b-a3b-instruct-gguf"
        );
        assert_eq!(
            copy_base("huihui_ai/qwen3-abliterated:8b"),
            "huihui_ai/qwen3-abliterated"
        );
        assert_eq!(
            copy_base("registry.local:5000/team/model"),
            "registry.local:5000/team/model"
        );
    }

    #[test]
    fn requests_name_an_endpoint_a_model_and_a_context() {
        let body = json!({"endpoint": "studio", "name": "qwen3:8b", "context": "max"});
        assert_eq!(
            parse_request(&body).unwrap(),
            ("studio", "qwen3:8b", Some(WantedContext::Max))
        );
        let body = json!({"endpoint": "local", "name": "qwen3:8b", "context": 131072});
        assert_eq!(
            parse_request(&body).unwrap().2,
            Some(WantedContext::Tokens(131_072))
        );
        let body = json!({"endpoint": "local", "name": "qwen3:8b"});
        assert_eq!(parse_request(&body).unwrap().2, None);
        for bad in [
            json!({"name": "qwen3:8b"}),
            json!({"endpoint": "local"}),
            json!({"endpoint": "local", "name": "two words"}),
            json!({"endpoint": "local", "name": "qwen3", "context": 0}),
            json!({"endpoint": "local", "name": "qwen3", "context": "huge"}),
        ] {
            assert_eq!(
                parse_request(&bad).unwrap_err().status,
                StatusCode::BAD_REQUEST
            );
        }
    }

    #[tokio::test]
    async fn a_pull_reports_progress_then_makes_the_long_context_copy_and_refreshes_discovery() {
        let stub = Stub::default();
        stub.registry.lock().unwrap().insert(
            "qwen4-uncensored:35b-a3b-q4km".into(),
            StubModel {
                show: show("qwen3moe", 262_144, true, "/blobs/sha256-qwen4"),
            },
        );
        let base = stub_ollama(stub.clone()).await;
        let source = endpoint("studio", &base, ProviderId::Mesh);
        let discovery = discovery();
        // The picker has already listed the peer, without the new model.
        let before = discovery
            .discovered(std::slice::from_ref(&source.source))
            .await;
        assert!(before[0].models.is_empty());
        let lists_before = stub.list_requests.load(Ordering::SeqCst);

        let jobs = PullJobs::new(KEEP_JOBS_FOR);
        let id = jobs
            .start(
                source,
                "qwen4-uncensored:35b-a3b-q4km",
                Some(WantedContext::Max),
                discovery,
            )
            .unwrap();
        // Progress sums the layers while the download runs.
        let mut seen = None;
        for _ in 0..1000 {
            let view = jobs.view(&id).unwrap();
            if view.total_bytes == 1100 {
                seen = Some(view);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let pulling = seen.expect("progress was reported");
        assert_eq!(pulling.state, JobState::Pulling);
        assert_eq!(pulling.completed_bytes, 350);
        stub.release.store(true, Ordering::SeqCst);

        let done = wait_done(&jobs, &id).await;
        assert_eq!(done.state, JobState::Done, "{done:?}");
        assert_eq!((done.completed_bytes, done.total_bytes), (1100, 1100));
        assert_eq!(done.tools, Some(true));
        assert_eq!(
            done.long_context_model.as_deref(),
            Some("qwen4-uncensored:long-context")
        );
        assert_eq!(done.error, None);
        let created = stub.created.lock().unwrap().clone();
        assert_eq!(
            created,
            vec![json!({
                "model": "qwen4-uncensored:long-context",
                "from": "qwen4-uncensored:35b-a3b-q4km",
                "parameters": {"num_ctx": 262_144},
                "stream": false,
            })]
        );

        // Discovery was refreshed when the job ended: the next read shows
        // both tags without asking the peer again.
        for _ in 0..1000 {
            if stub.list_requests.load(Ordering::SeqCst) > lists_before {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let lists_after_refresh = stub.list_requests.load(Ordering::SeqCst);
        assert!(lists_after_refresh > lists_before);
        let after = discovery
            .discovered(&[endpoint("studio", &base, ProviderId::Mesh).source])
            .await;
        assert_eq!(
            stub.list_requests.load(Ordering::SeqCst),
            lists_after_refresh
        );
        assert!(after[0]
            .models
            .contains(&"qwen4-uncensored:35b-a3b-q4km".to_string()));
        assert!(after[0]
            .models
            .contains(&"qwen4-uncensored:long-context".to_string()));
        assert_eq!(
            after[0]
                .configured_contexts
                .get("qwen4-uncensored:long-context"),
            Some(&262_144)
        );
    }

    #[tokio::test]
    async fn a_token_context_is_capped_at_the_trained_maximum_and_a_clash_gets_a_number() {
        let stub = Stub::default();
        stub.release.store(true, Ordering::SeqCst);
        let name = "hf.co/unsloth/Qwen3-Coder-GGUF:Q4_K_M";
        stub.registry.lock().unwrap().insert(
            name.into(),
            StubModel {
                show: show("qwen3", 131_072, true, "/blobs/sha256-coder"),
            },
        );
        // Someone else's copy already holds the name, made from other weights.
        stub.models.lock().unwrap().insert(
            "qwen3-coder-gguf:long-context".into(),
            StubModel {
                show: show("qwen3", 40_960, true, "/blobs/sha256-other"),
            },
        );
        let base = stub_ollama(stub.clone()).await;
        let jobs = PullJobs::new(KEEP_JOBS_FOR);
        let id = jobs
            .start(
                endpoint("local", &base, ProviderId::Ollama),
                name,
                Some(WantedContext::Tokens(1_000_000)),
                discovery(),
            )
            .unwrap();
        let done = wait_done(&jobs, &id).await;
        assert_eq!(done.state, JobState::Done, "{done:?}");
        assert_eq!(
            done.long_context_model.as_deref(),
            Some("qwen3-coder-gguf-2:long-context")
        );
        let created = stub.created.lock().unwrap().clone();
        assert_eq!(created[0]["parameters"]["num_ctx"], 131_072);
        assert_eq!(created[0]["from"], name);
    }

    #[tokio::test]
    async fn a_copy_of_the_same_weights_is_remade_in_place() {
        let stub = Stub::default();
        stub.release.store(true, Ordering::SeqCst);
        stub.registry.lock().unwrap().insert(
            "glm:flash".into(),
            StubModel {
                show: show("glm4", 131_072, true, "/blobs/sha256-glm"),
            },
        );
        stub.models.lock().unwrap().insert(
            "glm:long-context".into(),
            StubModel {
                show: show("glm4", 131_072, true, "/blobs/sha256-glm"),
            },
        );
        let base = stub_ollama(stub.clone()).await;
        let jobs = PullJobs::new(KEEP_JOBS_FOR);
        let id = jobs
            .start(
                endpoint("local", &base, ProviderId::Ollama),
                "glm:flash",
                Some(WantedContext::Max),
                discovery(),
            )
            .unwrap();
        let done = wait_done(&jobs, &id).await;
        assert_eq!(done.long_context_model.as_deref(), Some("glm:long-context"));
    }

    #[tokio::test]
    async fn a_model_already_serving_the_context_needs_no_copy() {
        let stub = Stub::default();
        stub.release.store(true, Ordering::SeqCst);
        let mut served = show("llama", 32_768, true, "/blobs/sha256-llama");
        served["parameters"] = json!("num_ctx 32768");
        stub.registry
            .lock()
            .unwrap()
            .insert("llama:8b".into(), StubModel { show: served });
        let base = stub_ollama(stub.clone()).await;
        let jobs = PullJobs::new(KEEP_JOBS_FOR);
        let id = jobs
            .start(
                endpoint("local", &base, ProviderId::Ollama),
                "llama:8b",
                Some(WantedContext::Max),
                discovery(),
            )
            .unwrap();
        let done = wait_done(&jobs, &id).await;
        assert_eq!(done.state, JobState::Done);
        assert_eq!(done.long_context_model, None);
        assert!(stub.created.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_model_without_tools_finishes_with_a_warning_and_no_copy() {
        let stub = Stub::default();
        stub.release.store(true, Ordering::SeqCst);
        stub.registry.lock().unwrap().insert(
            "gemma:2b".into(),
            StubModel {
                show: show("gemma", 8_192, false, "/blobs/sha256-gemma"),
            },
        );
        let base = stub_ollama(stub.clone()).await;
        let jobs = PullJobs::new(KEEP_JOBS_FOR);
        let id = jobs
            .start(
                endpoint("local", &base, ProviderId::Ollama),
                "gemma:2b",
                Some(WantedContext::Max),
                discovery(),
            )
            .unwrap();
        let done = wait_done(&jobs, &id).await;
        assert_eq!(done.state, JobState::Done);
        assert_eq!(done.tools, Some(false));
        assert_eq!(done.warning.as_deref(), Some(NO_TOOLS_WARNING));
        assert_eq!(done.long_context_model, None);
        assert!(stub.created.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_pull_reports_ollamas_words_and_frees_the_endpoint() {
        let stub = Stub::default();
        let base = stub_ollama(stub.clone()).await;
        let jobs = PullJobs::new(KEEP_JOBS_FOR);
        let id = jobs
            .start(
                endpoint("local", &base, ProviderId::Ollama),
                "no-such-model",
                None,
                discovery(),
            )
            .unwrap();
        let failed = wait_done(&jobs, &id).await;
        assert_eq!(failed.state, JobState::Failed);
        assert_eq!(
            failed.error.as_deref(),
            Some("pull model manifest: file does not exist")
        );
        // A finished job no longer holds the endpoint.
        assert!(jobs
            .start(
                endpoint("local", &base, ProviderId::Ollama),
                "no-such-model",
                None,
                discovery()
            )
            .is_ok());
    }

    #[tokio::test]
    async fn a_second_pull_on_the_same_endpoint_is_refused_while_one_runs() {
        let stub = Stub::default();
        stub.registry.lock().unwrap().insert(
            "qwen3:8b".into(),
            StubModel {
                show: show("qwen3", 40_960, true, "/blobs/sha256-q"),
            },
        );
        let base = stub_ollama(stub.clone()).await;
        let jobs = PullJobs::new(KEEP_JOBS_FOR);
        let first = jobs
            .start(
                endpoint("studio", &base, ProviderId::Mesh),
                "qwen3:8b",
                None,
                discovery(),
            )
            .unwrap();
        let refused = jobs
            .start(
                endpoint("studio", &base, ProviderId::Mesh),
                "glm:flash",
                None,
                discovery(),
            )
            .unwrap_err();
        assert_eq!(refused.status, StatusCode::CONFLICT);
        assert!(refused.error.contains("qwen3:8b"), "{}", refused.error);
        // Another endpoint is not held up.
        assert!(jobs
            .start(
                endpoint("local", &base, ProviderId::Ollama),
                "glm:flash",
                None,
                discovery()
            )
            .is_ok());
        stub.release.store(true, Ordering::SeqCst);
        assert_eq!(wait_done(&jobs, &first).await.state, JobState::Done);
    }

    #[tokio::test]
    async fn finished_jobs_are_forgotten_after_the_keep_window() {
        let stub = Stub::default();
        let base = stub_ollama(stub.clone()).await;
        let jobs = PullJobs::new(Duration::from_millis(50));
        let id = jobs
            .start(
                endpoint("local", &base, ProviderId::Ollama),
                "missing",
                None,
                discovery(),
            )
            .unwrap();
        wait_done(&jobs, &id).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(jobs.view(&id), None);
    }

    #[tokio::test]
    async fn only_ollama_endpoints_are_accepted() {
        let stub = Stub::default();
        let base = stub_ollama(stub).await;
        let client = reqwest::Client::new();
        let mut env = ProviderEnv::default();
        env.vars.insert(
            "OCEAN_MESH_PEERS".into(),
            format!("studio={base},gateway=http://127.0.0.1:9/openai"),
        );
        env.vars
            .insert("OCEAN_OLLAMA_BASE_URL".into(), base.clone());

        let studio = resolve_endpoint(&client, &env, "studio").await.unwrap();
        assert_eq!(studio.source.provider, ProviderId::Mesh);
        assert_eq!(studio.root, base.strip_suffix("/v1").unwrap());
        let local = resolve_endpoint(&client, &env, "local").await.unwrap();
        assert_eq!(local.source.provider, ProviderId::Ollama);

        let not_ollama = resolve_endpoint(&client, &env, "gateway")
            .await
            .unwrap_err();
        assert_eq!(not_ollama.status, StatusCode::BAD_REQUEST);
        assert_eq!(
            not_ollama.error,
            "pulling is only supported for Ollama endpoints"
        );
        let unknown = resolve_endpoint(&client, &env, "attic").await.unwrap_err();
        assert_eq!(unknown.status, StatusCode::NOT_FOUND);

        let no_local = resolve_endpoint(&client, &ProviderEnv::default(), "local")
            .await
            .unwrap_err();
        assert_eq!(no_local.status, StatusCode::BAD_REQUEST);
    }
}
