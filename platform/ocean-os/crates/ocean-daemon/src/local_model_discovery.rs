//! Discovery of the models a configured local or OpenAI-compatible endpoint
//! actually serves, for the model picker and `POST /v1/model` validation.
//!
//! `ocean-providers` decides which endpoints may be asked
//! ([`ocean_providers::local_model_sources`]) and how a discovered id routes;
//! this module owns the HTTP requests and their cache. Discovery is advisory:
//! it never blocks the picker for longer than [`REFRESH_TIMEOUT`], and an
//! endpoint that is down contributes nothing rather than an error.
//!
//! A mesh peer (`OCEAN_MESH_PEERS`) is the exception: its last good listing is
//! kept for the life of the process and reported with `reachable: false`, so a
//! peer that goes offline shows its models as unavailable instead of dropping
//! them from the picker. Reachable means the peer answered its listing within
//! the last [`OFFLINE_AFTER`]: a busy peer whose capability lookups run late,
//! or whose listing misses one refresh, keeps its last good listing and stays
//! reachable. Each model's capabilities are remembered per endpoint and listed
//! `created` stamp, so a refresh asks only about models it has not seen.

use ocean_providers::{DiscoveredLocalModels, LocalModelSource, ProviderId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Per-request budget. The endpoints are local; a slow answer is a busy or
/// absent server, and the picker must not wait on it.
const REQUEST_TIMEOUT: Duration = Duration::from_millis(1500);
/// Upper bound on one endpoint's whole refresh (listing plus capabilities).
const REFRESH_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a successful listing is served before it is refreshed.
const FRESH_FOR: Duration = Duration::from_secs(30);
/// How long a failed refresh is remembered before the endpoint is retried.
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(5);
/// How long the last good listing outlives a failing endpoint, so a restart
/// or a dropped request does not empty the picker.
const KEEP_LAST_GOOD_FOR: Duration = Duration::from_secs(300);
/// How long an endpoint may go without answering its listing before a mesh
/// peer's models are reported unavailable. A busy peer can miss a refresh
/// (the Studio's Ollama sometimes takes seconds to answer while it loads a
/// model); one miss must not flip the picker.
const OFFLINE_AFTER: Duration = Duration::from_secs(60);
/// Concurrent capability lookups against one endpoint.
const SHOW_CONCURRENCY: usize = 8;

struct Entry {
    checked_at: Instant,
    refresh_failed: bool,
    /// When the endpoint last answered its listing.
    last_answered: Option<Instant>,
    last_good: Option<(Instant, Vec<String>)>,
}

/// What one refresh learned about an endpoint.
enum Refresh {
    /// The endpoint answered and every listed model was checked: the
    /// tool-capable models it serves.
    Listed(Vec<String>),
    /// The endpoint answered its listing, but not every capability lookup
    /// completed. Nothing is proven absent; the last good listing stands.
    Unverified,
    /// The endpoint's listing could not be read.
    Unreachable,
}

/// `(provider, base url, model id, listed created stamp)`.
type CapabilityKey = (String, String, String, Option<i64>);
/// Capabilities each endpoint reported per model. A model's capabilities do not
/// change while its listed `created` stamp stays the same.
type CapabilityCache = Arc<Mutex<HashMap<CapabilityKey, Vec<String>>>>;

/// Cached, time-bounded model discovery keyed by provider and base URL.
pub(super) struct LocalModelDiscovery {
    client: reqwest::Client,
    entries: Mutex<HashMap<(String, String), Entry>>,
    capabilities: CapabilityCache,
    fresh_for: Duration,
    retry_after_failure: Duration,
    keep_last_good_for: Duration,
    offline_after: Duration,
}

/// The daemon's process-wide discovery cache.
pub(super) fn shared() -> &'static LocalModelDiscovery {
    static SHARED: OnceLock<LocalModelDiscovery> = OnceLock::new();
    SHARED.get_or_init(|| {
        LocalModelDiscovery::new(FRESH_FOR, RETRY_AFTER_FAILURE, KEEP_LAST_GOOD_FOR)
    })
}

impl LocalModelDiscovery {
    pub(super) fn new(
        fresh_for: Duration,
        retry_after_failure: Duration,
        keep_last_good_for: Duration,
    ) -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .build()
                .unwrap_or_default(),
            entries: Mutex::new(HashMap::new()),
            capabilities: CapabilityCache::default(),
            fresh_for,
            retry_after_failure,
            keep_last_good_for,
            offline_after: OFFLINE_AFTER,
        }
    }

    /// Report an endpoint unreachable once it has not answered for `after`.
    #[cfg(test)]
    fn with_offline_after(mut self, after: Duration) -> Self {
        self.offline_after = after;
        self
    }

    /// Tool-capable models per source, refreshing any source whose cached
    /// listing has expired. A source with no usable listing is omitted.
    pub(super) async fn discovered(
        &self,
        sources: &[LocalModelSource],
    ) -> Vec<DiscoveredLocalModels> {
        let mut refreshes = tokio::task::JoinSet::new();
        for (index, source) in sources.iter().enumerate() {
            if !self.needs_refresh(source) {
                continue;
            }
            let client = self.client.clone();
            let source = source.clone();
            let capabilities = self.capabilities.clone();
            refreshes.spawn(async move {
                (
                    index,
                    fetch_tool_capable_models(&client, &source, &capabilities).await,
                )
            });
        }
        while let Some(joined) = refreshes.join_next().await {
            if let Ok((index, refresh)) = joined {
                self.store(&sources[index], refresh);
            }
        }
        sources
            .iter()
            .filter_map(|source| {
                let (models, reachable) = self.usable(source)?;
                Some(DiscoveredLocalModels {
                    provider: source.provider.as_str().into(),
                    base_url: source.base_url.clone(),
                    models,
                    reachable,
                })
            })
            .collect()
    }

    fn needs_refresh(&self, source: &LocalModelSource) -> bool {
        let entries = self.entries.lock().expect("discovery cache poisoned");
        entries.get(&key(source)).is_none_or(|entry| {
            let wait = if entry.refresh_failed {
                self.retry_after_failure
            } else {
                self.fresh_for
            };
            entry.checked_at.elapsed() >= wait
        })
    }

    fn store(&self, source: &LocalModelSource, refresh: Refresh) {
        let now = Instant::now();
        let mut entries = self.entries.lock().expect("discovery cache poisoned");
        let entry = entries.entry(key(source)).or_insert(Entry {
            checked_at: now,
            refresh_failed: false,
            last_answered: None,
            last_good: None,
        });
        entry.checked_at = now;
        entry.refresh_failed = !matches!(refresh, Refresh::Listed(_));
        if !matches!(refresh, Refresh::Unreachable) {
            entry.last_answered = Some(now);
        }
        match refresh {
            Refresh::Listed(models) => entry.last_good = Some((now, models)),
            Refresh::Unverified => tracing::debug!(
                provider = source.provider.as_str(),
                base_url = %source.base_url,
                "local model discovery left models unverified; keeping the last good listing"
            ),
            Refresh::Unreachable => tracing::debug!(
                provider = source.provider.as_str(),
                base_url = %source.base_url,
                "local model discovery failed; serving the catalog without it"
            ),
        }
    }

    /// The listing to serve for `source` and whether it answered within
    /// [`OFFLINE_AFTER`]. A mesh peer's last good listing never expires.
    fn usable(&self, source: &LocalModelSource) -> Option<(Vec<String>, bool)> {
        let entries = self.entries.lock().expect("discovery cache poisoned");
        let entry = entries.get(&key(source))?;
        let (listed_at, models) = entry.last_good.as_ref()?;
        let keep =
            source.provider == ProviderId::Mesh || listed_at.elapsed() <= self.keep_last_good_for;
        let reachable = entry
            .last_answered
            .is_some_and(|at| at.elapsed() <= self.offline_after);
        keep.then(|| (models.clone(), reachable))
    }
}

fn key(source: &LocalModelSource) -> (String, String) {
    (
        source.provider.as_str().to_string(),
        source.base_url.trim().trim_end_matches('/').to_string(),
    )
}

#[derive(serde::Deserialize)]
struct ListedModels {
    data: Vec<ListedModel>,
}

#[derive(serde::Deserialize)]
struct ListedModel {
    id: String,
    /// OpenAI-style creation time; Ollama moves it when a model is re-pulled.
    #[serde(default)]
    created: Option<i64>,
}

enum Capabilities {
    /// The backend reported this model's capabilities.
    Known(Vec<String>),
    /// The backend has no capability endpoint (llama.cpp, a hosted gateway).
    NoEndpoint,
    /// The lookup did not complete; nothing is known.
    Failed,
}

/// `GET {base}/models`, narrowed to models that can call tools when the
/// backend can say so. The listing decides whether the endpoint answered; the
/// capability lookups that follow share what is left of [`REFRESH_TIMEOUT`].
async fn fetch_tool_capable_models(
    client: &reqwest::Client,
    source: &LocalModelSource,
    cache: &CapabilityCache,
) -> Refresh {
    let started = Instant::now();
    let base = source.base_url.trim().trim_end_matches('/');
    let bearer = source.bearer.as_ref().map(|secret| secret.expose());
    let mut request = client.get(format!("{base}/models"));
    if let Some(bearer) = bearer {
        request = request.bearer_auth(bearer);
    }
    let listed = async {
        request
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json::<ListedModels>()
            .await
            .ok()
    };
    let Some(listed) = listed.await else {
        return Refresh::Unreachable;
    };
    let mut models: Vec<(String, Option<i64>)> = Vec::new();
    for model in listed.data {
        if ocean_providers::is_local_model_name(&model.id)
            && !models.iter().any(|(id, _)| *id == model.id)
        {
            models.push((model.id, model.created));
        }
    }
    let ids = || models.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();

    // Ollama serves its native API beside `/v1`; `/api/show` reports each
    // model's capabilities. llama.cpp has no such endpoint, and neither does
    // an arbitrary compatible gateway, so everything they list is offered.
    if source.provider == ProviderId::LlamaCpp {
        return Refresh::Listed(ids());
    }
    let Some(root) = base.strip_suffix("/v1") else {
        return Refresh::Listed(ids());
    };
    if models.is_empty() {
        return Refresh::Listed(Vec::new());
    }
    let (provider, endpoint) = key(source);
    let cache_key = |(id, created): &(String, Option<i64>)| {
        (provider.clone(), endpoint.clone(), id.clone(), *created)
    };
    let mut capabilities: Vec<Option<Vec<String>>> = {
        let mut cached = cache.lock().expect("capability cache poisoned");
        // Forget models this endpoint no longer lists (or lists re-created).
        let current: Vec<CapabilityKey> = models.iter().map(cache_key).collect();
        cached.retain(|stored, _| {
            stored.0 != provider || stored.1 != endpoint || current.contains(stored)
        });
        current.iter().map(|key| cached.get(key).cloned()).collect()
    };
    let remember = |index: usize, known: &[String]| {
        cache
            .lock()
            .expect("capability cache poisoned")
            .insert(cache_key(&models[index]), known.to_vec());
    };

    let budget = REFRESH_TIMEOUT.saturating_sub(started.elapsed());
    let lookups = async {
        // With nothing cached for this endpoint, one probe decides whether it
        // has a capability endpoint at all, so a gateway listing hundreds of
        // models is asked exactly once.
        if capabilities.iter().all(Option::is_none) {
            match show_capabilities(client, root, bearer, &models[0].0).await {
                Capabilities::NoEndpoint => return Some(Refresh::Listed(ids())),
                Capabilities::Failed => return Some(Refresh::Unverified),
                Capabilities::Known(known) => {
                    remember(0, &known);
                    capabilities[0] = Some(known);
                }
            }
        }
        let mut pending = (0..models.len())
            .filter(|index| capabilities[*index].is_none())
            .collect::<Vec<_>>()
            .into_iter();
        loop {
            let mut lookups = tokio::task::JoinSet::new();
            for index in pending.by_ref().take(SHOW_CONCURRENCY) {
                let client = client.clone();
                let root = root.to_string();
                let bearer = bearer.map(str::to_string);
                let id = models[index].0.clone();
                lookups.spawn(async move {
                    (
                        index,
                        show_capabilities(&client, &root, bearer.as_deref(), &id).await,
                    )
                });
            }
            if lookups.is_empty() {
                break;
            }
            while let Some(joined) = lookups.join_next().await {
                // A dropped task means nothing was learned about this model.
                if let Ok((index, Capabilities::Known(known))) = joined {
                    remember(index, &known);
                    capabilities[index] = Some(known);
                }
            }
        }
        None
    };
    match tokio::time::timeout(budget, lookups).await {
        Ok(Some(early)) => return early,
        Ok(None) => {}
        Err(_) => return Refresh::Unverified,
    }
    // A listing is only a proof of what the endpoint serves once every model
    // has been asked. A model whose lookup did not complete is unknown, not
    // absent: a partial list stored as a success would be served as a veto
    // against a tool-capable model for as long as it is cached, and would
    // replace the complete listing below. Report it unverified instead, so the
    // last good listing stands and the endpoint is asked again shortly; what
    // was learned is cached, so the next refresh asks only about the rest.
    if capabilities.iter().any(Option::is_none) {
        return Refresh::Unverified;
    }
    Refresh::Listed(
        models
            .into_iter()
            .zip(capabilities)
            .filter(|(_, capabilities)| {
                capabilities
                    .as_ref()
                    .is_some_and(|known| known.iter().any(|capability| capability == "tools"))
            })
            .map(|((id, _), _)| id)
            .collect(),
    )
}

async fn show_capabilities(
    client: &reqwest::Client,
    root: &str,
    bearer: Option<&str>,
    model: &str,
) -> Capabilities {
    let mut request = client
        .post(format!("{root}/api/show"))
        .json(&serde_json::json!({ "model": model }));
    if let Some(bearer) = bearer {
        request = request.bearer_auth(bearer);
    }
    let Ok(response) = request.send().await else {
        return Capabilities::Failed;
    };
    if response.status().is_server_error() {
        return Capabilities::Failed;
    }
    if !response.status().is_success() {
        return Capabilities::NoEndpoint;
    }
    let Ok(body) = response.json::<serde_json::Value>().await else {
        return Capabilities::NoEndpoint;
    };
    match body.get("capabilities").and_then(|value| value.as_array()) {
        Some(capabilities) => Capabilities::Known(
            capabilities
                .iter()
                .filter_map(|capability| capability.as_str().map(str::to_string))
                .collect(),
        ),
        None => Capabilities::NoEndpoint,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use axum::{routing::get, routing::post, Json, Router};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// A stub endpoint. `capabilities` maps a model id to what `/api/show`
    /// reports; `None` serves no `/api/show` at all (the llama.cpp shape).
    pub(crate) struct StubEndpoint {
        pub(crate) base_url: String,
        pub(crate) list_requests: Arc<AtomicUsize>,
        pub(crate) show_requests: Arc<AtomicUsize>,
        server: tokio::task::JoinHandle<()>,
    }

    impl StubEndpoint {
        pub(crate) fn stop(&self) {
            self.server.abort();
        }
    }

    pub(crate) async fn stub_endpoint(
        models: &[&str],
        capabilities: Option<&[(&str, &[&str])]>,
    ) -> StubEndpoint {
        stub_endpoint_on("127.0.0.1:0", models, capabilities, &[]).await
    }

    /// A stub on `address`; `/api/show` never answers for `unreachable` models.
    pub(crate) async fn stub_endpoint_on(
        address: &str,
        models: &[&str],
        capabilities: Option<&[(&str, &[&str])]>,
        unreachable: &[&str],
    ) -> StubEndpoint {
        let list_requests = Arc::new(AtomicUsize::new(0));
        let show_requests = Arc::new(AtomicUsize::new(0));
        let listing = json!({
            "object": "list",
            "data": models.iter().map(|id| json!({"id": id, "object": "model"})).collect::<Vec<_>>(),
        });
        let counter = list_requests.clone();
        let mut app = Router::new().route(
            "/v1/models",
            get(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                let listing = listing.clone();
                async move { Json(listing) }
            }),
        );
        if let Some(capabilities) = capabilities {
            let capabilities: HashMap<String, Vec<String>> = capabilities
                .iter()
                .map(|(id, caps)| {
                    (
                        (*id).to_string(),
                        caps.iter().map(|cap| (*cap).to_string()).collect(),
                    )
                })
                .collect();
            let unreachable: Vec<String> = unreachable.iter().map(|id| (*id).to_string()).collect();
            let counter = show_requests.clone();
            app = app.route(
                "/api/show",
                post(move |Json(body): Json<serde_json::Value>| {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let model = body["model"].as_str().unwrap_or_default().to_string();
                    let found = capabilities.get(&model).cloned();
                    async move {
                        // A busy model never answers.
                        if unreachable.contains(&model) {
                            std::future::pending::<()>().await;
                        }
                        match found {
                            Some(capabilities) => {
                                Ok(Json(json!({"capabilities": capabilities, "details": {}})))
                            }
                            None => Err(axum::http::StatusCode::NOT_FOUND),
                        }
                    }
                }),
            );
        }
        let listener = tokio::net::TcpListener::bind(address)
            .await
            .expect("bind stub endpoint");
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        StubEndpoint {
            base_url,
            list_requests,
            show_requests,
            server,
        }
    }

    impl StubEndpoint {
        /// The `host:port` this stub answers on.
        pub(crate) fn address(&self) -> String {
            self.base_url
                .trim_start_matches("http://")
                .trim_end_matches("/v1")
                .to_string()
        }
    }

    /// The Studio's Ollama shape: tool models, one without tools, one embedder.
    pub(crate) const OLLAMA_MODELS: [&str; 4] = [
        "qwen3.8:27b-nvfp4",
        "hf.co/Org/Model_GGUF:Q4_K_M",
        "embeddinggemma-2:740m",
        "mimo-v2.6:9b-nvfp4",
    ];
    pub(crate) const OLLAMA_CAPABILITIES: [(&str, &[&str]); 4] = [
        ("qwen3.8:27b-nvfp4", &["completion", "vision", "tools"]),
        ("hf.co/Org/Model_GGUF:Q4_K_M", &["completion", "vision"]),
        ("embeddinggemma-2:740m", &["embedding"]),
        ("mimo-v2.6:9b-nvfp4", &["completion", "tools", "thinking"]),
    ];

    fn source(provider: ProviderId, base_url: &str) -> LocalModelSource {
        LocalModelSource {
            provider,
            base_url: base_url.to_string(),
            bearer: None,
        }
    }

    fn cache(fresh_for: Duration) -> LocalModelDiscovery {
        LocalModelDiscovery::new(fresh_for, Duration::ZERO, Duration::from_secs(300))
    }

    #[tokio::test]
    async fn ollama_backend_lists_only_tool_capable_models() {
        let stub = stub_endpoint(&OLLAMA_MODELS, Some(&OLLAMA_CAPABILITIES)).await;
        let sources = [source(ProviderId::OpenAiCompatible, &stub.base_url)];

        let found = cache(Duration::from_secs(60)).discovered(&sources).await;

        assert_eq!(
            found,
            [DiscoveredLocalModels {
                provider: "openai-compatible".into(),
                base_url: stub.base_url.clone(),
                models: vec!["qwen3.8:27b-nvfp4".into(), "mimo-v2.6:9b-nvfp4".into()],
                reachable: true,
            }],
            "the embedding model and the model without tools are skipped"
        );
        assert_eq!(stub.show_requests.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn backend_without_a_capability_endpoint_lists_what_it_serves() {
        // llama.cpp's `/v1/models` with no `/api/show`: one probe, then all.
        let stub = stub_endpoint(&["seatC", "other"], None).await;
        let compatible = [source(ProviderId::OpenAiCompatible, &stub.base_url)];
        let found = cache(Duration::from_secs(60)).discovered(&compatible).await;
        assert_eq!(found[0].models, ["seatC", "other"]);

        // The llama-cpp provider is never asked for capabilities.
        let stub = stub_endpoint(&["seatC"], Some(&[("seatC", &["embedding"])])).await;
        let llama = [source(ProviderId::LlamaCpp, &stub.base_url)];
        let found = cache(Duration::from_secs(60)).discovered(&llama).await;
        assert_eq!(found[0].provider, "llama-cpp");
        assert_eq!(found[0].models, ["seatC"]);
        assert_eq!(stub.show_requests.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn listing_is_cached_until_its_refresh_interval() {
        let stub = stub_endpoint(&["seatC"], None).await;
        let sources = [source(ProviderId::LlamaCpp, &stub.base_url)];

        let cached = cache(Duration::from_secs(60));
        for _ in 0..3 {
            assert_eq!(cached.discovered(&sources).await[0].models, ["seatC"]);
        }
        assert_eq!(stub.list_requests.load(Ordering::SeqCst), 1);

        let uncached = cache(Duration::ZERO);
        for _ in 0..3 {
            assert_eq!(uncached.discovered(&sources).await[0].models, ["seatC"]);
        }
        assert_eq!(stub.list_requests.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn an_offline_mesh_peer_keeps_its_models_and_reports_unreachable() {
        let stub = stub_endpoint(&OLLAMA_MODELS, Some(&OLLAMA_CAPABILITIES)).await;
        let sources = [source(ProviderId::Mesh, &stub.base_url)];
        // A keep window this short drops a local endpoint's listing (below);
        // a mesh peer's listing outlives it.
        let discovery =
            LocalModelDiscovery::new(Duration::ZERO, Duration::ZERO, Duration::from_millis(100))
                .with_offline_after(Duration::from_millis(200));
        let up = discovery.discovered(&sources).await;
        assert_eq!(
            up,
            [DiscoveredLocalModels {
                provider: "mesh".into(),
                base_url: stub.base_url.clone(),
                models: vec!["qwen3.8:27b-nvfp4".into(), "mimo-v2.6:9b-nvfp4".into()],
                reachable: true,
            }]
        );

        stub.stop();
        tokio::time::sleep(Duration::from_millis(400)).await;
        let started = Instant::now();
        let down = discovery.discovered(&sources).await;
        assert!(started.elapsed() < REFRESH_TIMEOUT + Duration::from_secs(1));
        assert_eq!(down.len(), 1, "the peer's models stay listed");
        assert_eq!(down[0].models, up[0].models);
        assert!(!down[0].reachable, "...as unavailable");
    }

    #[tokio::test]
    async fn capabilities_are_asked_once_per_model() {
        let stub = stub_endpoint(&OLLAMA_MODELS, Some(&OLLAMA_CAPABILITIES)).await;
        let sources = [source(ProviderId::Mesh, &stub.base_url)];
        let discovery = cache(Duration::ZERO);
        let first = discovery.discovered(&sources).await;
        assert_eq!(stub.show_requests.load(Ordering::SeqCst), 4);
        for _ in 0..3 {
            assert_eq!(discovery.discovered(&sources).await, first);
        }
        assert_eq!(
            stub.list_requests.load(Ordering::SeqCst),
            4,
            "the listing is re-read"
        );
        assert_eq!(
            stub.show_requests.load(Ordering::SeqCst),
            4,
            "...but known models are not asked again"
        );
    }

    #[tokio::test]
    async fn a_busy_mesh_peer_keeps_its_models_ready() {
        // A peer that answers its listing but runs late on a capability lookup
        // (the Studio's Ollama while it generates) is busy, not gone.
        let first = stub_endpoint(&OLLAMA_MODELS, Some(&OLLAMA_CAPABILITIES)).await;
        let address = first.address();
        let sources = [source(ProviderId::Mesh, &first.base_url)];
        let discovery = cache(Duration::ZERO);
        let up = discovery.discovered(&sources).await;
        assert!(up[0].reachable);
        first.stop();

        // Same address, one new model whose lookup never answers.
        let mut models = OLLAMA_MODELS.to_vec();
        models.push("qwen3.9:32b");
        let mut capabilities = OLLAMA_CAPABILITIES.to_vec();
        capabilities.push(("qwen3.9:32b", &["completion", "tools"]));
        let mut busy = None;
        for _ in 0..40 {
            if tokio::net::TcpListener::bind(&address).await.is_ok() {
                busy = Some(
                    stub_endpoint_on(&address, &models, Some(&capabilities), &["qwen3.9:32b"])
                        .await,
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let busy = busy.expect("the stub address is free again");

        let started = Instant::now();
        let found = discovery.discovered(&sources).await;
        assert!(started.elapsed() < REFRESH_TIMEOUT + Duration::from_secs(1));
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].models, up[0].models,
            "the last good listing stands"
        );
        assert!(found[0].reachable, "and the peer stays ready");
        assert_eq!(
            busy.show_requests.load(Ordering::SeqCst),
            1,
            "only the unseen model is asked"
        );
    }

    #[tokio::test]
    async fn a_peer_that_misses_a_refresh_stays_ready_until_the_grace_ends() {
        let stub = stub_endpoint(&OLLAMA_MODELS, Some(&OLLAMA_CAPABILITIES)).await;
        let sources = [source(ProviderId::Mesh, &stub.base_url)];
        let discovery = cache(Duration::ZERO).with_offline_after(Duration::from_millis(600));
        let up = discovery.discovered(&sources).await;
        assert!(up[0].reachable);

        stub.stop();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let missed = discovery.discovered(&sources).await;
        assert_eq!(missed[0].models, up[0].models);
        assert!(
            missed[0].reachable,
            "one missed listing does not flip the peer"
        );

        tokio::time::sleep(Duration::from_millis(700)).await;
        let gone = discovery.discovered(&sources).await;
        assert_eq!(gone[0].models, up[0].models);
        assert!(
            !gone[0].reachable,
            "a peer silent past the grace is unavailable"
        );
    }

    #[tokio::test]
    async fn a_mesh_peer_never_reached_lists_nothing_and_does_not_error() {
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_url = format!("http://{}/v1", closed.local_addr().unwrap());
        drop(closed);
        let found = cache(Duration::ZERO)
            .discovered(&[source(ProviderId::Mesh, &dead_url)])
            .await;
        assert!(found.is_empty());
    }

    #[tokio::test]
    async fn endpoint_down_yields_nothing_then_keeps_the_last_good_listing() {
        // Never reachable: no entry at all, quickly.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_url = format!("http://{}/v1", closed.local_addr().unwrap());
        drop(closed);
        let started = Instant::now();
        let found = cache(Duration::ZERO)
            .discovered(&[source(ProviderId::OpenAiCompatible, &dead_url)])
            .await;
        assert!(found.is_empty());
        assert!(started.elapsed() < REFRESH_TIMEOUT + Duration::from_secs(1));

        // Reachable, then gone: the last good listing is still served.
        let stub = stub_endpoint(&["seatC"], None).await;
        let sources = [source(ProviderId::LlamaCpp, &stub.base_url)];
        let discovery = cache(Duration::ZERO);
        assert_eq!(discovery.discovered(&sources).await[0].models, ["seatC"]);
        stub.stop();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(discovery.discovered(&sources).await[0].models, ["seatC"]);

        // ...but not once it is older than the keep window.
        let stub = stub_endpoint(&["seatC"], None).await;
        let sources = [source(ProviderId::LlamaCpp, &stub.base_url)];
        let forgetful =
            LocalModelDiscovery::new(Duration::ZERO, Duration::ZERO, Duration::from_millis(250));
        assert_eq!(forgetful.discovered(&sources).await.len(), 1);
        stub.stop();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(forgetful.discovered(&sources).await.is_empty());
    }
}
