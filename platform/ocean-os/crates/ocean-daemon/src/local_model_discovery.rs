//! Discovery of the models a configured local or OpenAI-compatible endpoint
//! actually serves, for the model picker and `POST /v1/model` validation.
//!
//! `ocean-providers` decides which endpoints may be asked
//! ([`ocean_providers::local_model_sources`]) and how a discovered id routes;
//! this module owns the HTTP requests and their cache. Discovery is advisory:
//! it never blocks the picker for longer than [`REFRESH_TIMEOUT`], and an
//! endpoint that is down contributes nothing rather than an error. A mesh
//! peer with a listing never blocks it at all: it is refreshed in the
//! background, with a budget sized for a peer reached through a relay.
//!
//! A mesh peer (`OCEAN_MESH_PEERS`) is the exception: its last good listing is
//! kept for the life of the process and reported with `reachable: false`, so a
//! peer that goes offline shows its models as unavailable instead of dropping
//! them from the picker. Reachable means the peer answered its listing within
//! the last [`OFFLINE_AFTER`]: a busy peer whose capability lookups run late,
//! or whose listing misses one refresh, keeps its last good listing and stays
//! reachable. Each model's capabilities are remembered per endpoint and listed
//! `created` stamp, so a refresh asks only about models it has not seen.
//!
//! A running daemon re-lists its mesh peers on a timer
//! ([`keep_mesh_peers_warm`]), so readiness stays current while nobody opens
//! the picker: the first read after a quiet minute reports the peer as it is.

use ocean_providers::{DiscoveredLocalModels, LocalModelSource, ProviderId};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Per-request budget. The endpoints are local; a slow answer is a busy or
/// absent server, and the picker must not wait on it.
const REQUEST_TIMEOUT: Duration = Duration::from_millis(1500);
/// Upper bound on one endpoint's whole refresh (listing plus capabilities).
const REFRESH_TIMEOUT: Duration = Duration::from_secs(3);
/// A mesh peer with a listing is refreshed in the background while that
/// listing is served, so nothing waits on it and it gets a patient budget: a
/// peer reached through a relay pays most of a second per round trip, and a
/// busy one adds seconds on top.
const BACKGROUND_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const BACKGROUND_REFRESH_TIMEOUT: Duration = Duration::from_secs(20);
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
/// How often a running daemon looks at its mesh peers. A peer is re-listed
/// once its listing is older than [`FRESH_FOR`], so a reachable peer answers
/// about every 30 to 40 seconds, well inside [`OFFLINE_AFTER`].
const KEEP_WARM_EVERY: Duration = Duration::from_secs(10);
/// Concurrent capability lookups against one endpoint.
const SHOW_CONCURRENCY: usize = 8;

/// Time limits for one refresh: each request, and the whole refresh.
#[derive(Debug, Clone, Copy)]
struct Budget {
    request: Duration,
    refresh: Duration,
}

/// A refresh the picker waits on.
const INLINE: Budget = Budget {
    request: REQUEST_TIMEOUT,
    refresh: REFRESH_TIMEOUT,
};
/// A mesh peer's refresh that nobody waits on.
const BACKGROUND: Budget = Budget {
    request: BACKGROUND_REQUEST_TIMEOUT,
    refresh: BACKGROUND_REFRESH_TIMEOUT,
};

/// `(provider, normalized base url)`.
type SourceKey = (String, String);
type Entries = Arc<Mutex<HashMap<SourceKey, Entry>>>;

struct Entry {
    checked_at: Instant,
    refresh_failed: bool,
    /// When the endpoint last answered its listing.
    last_answered: Option<Instant>,
    last_good: Option<(Instant, Listing)>,
}

#[derive(Clone, Default)]
struct Listing {
    models: Vec<String>,
    ollama_tags: BTreeMap<String, String>,
}

impl Listing {
    fn with_tags(mut self, tags: Vec<OllamaTag>) -> Self {
        let served: HashSet<_> = self.models.iter().cloned().collect();
        let digests: HashSet<_> = tags
            .iter()
            .filter(|tag| served.contains(tag.name.as_str()))
            .map(|tag| tag.digest.as_str())
            .collect();
        // A native alias may be absent from the compatible listing.
        for tag in tags
            .iter()
            .filter(|tag| digests.contains(tag.digest.as_str()))
        {
            self.ollama_tags
                .insert(tag.name.clone(), tag.digest.clone());
            if !served.contains(tag.name.as_str()) {
                self.models.push(tag.name.clone());
            }
        }
        self
    }
}

/// What one refresh learned about an endpoint.
enum Refresh {
    /// The endpoint answered and every listed model was checked: the
    /// tool-capable models it serves.
    Listed(Listing),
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
    entries: Entries,
    /// Mesh peers with a background refresh under way; at most one each.
    in_background: Arc<Mutex<HashSet<SourceKey>>>,
    capabilities: CapabilityCache,
    fresh_for: Duration,
    retry_after_failure: Duration,
    keep_last_good_for: Duration,
    offline_after: Duration,
    inline: Budget,
    background: Budget,
}

/// The daemon's process-wide discovery cache.
pub(super) fn shared() -> &'static LocalModelDiscovery {
    static SHARED: OnceLock<LocalModelDiscovery> = OnceLock::new();
    SHARED.get_or_init(|| {
        LocalModelDiscovery::new(FRESH_FOR, RETRY_AFTER_FAILURE, KEEP_LAST_GOOD_FOR)
    })
}

/// Keep the configured mesh peers' readiness current until `shutdown`.
/// Readiness counts from a peer's last answer, and a picker read refreshes a
/// peer only in the background, so without this the first read after a quiet
/// minute reports every peer model unavailable. Local endpoints are not
/// polled: a read refreshes them inline.
pub(super) async fn keep_mesh_peers_warm(shutdown: CancellationToken) {
    let mesh_peers = || async {
        tokio::task::spawn_blocking(|| {
            let env = ocean_providers::ProviderEnv::from_process();
            ocean_providers::local_model_sources(&env)
                .into_iter()
                .filter(|source| source.provider == ProviderId::Mesh)
                .collect()
        })
        .await
        .unwrap_or_default()
    };
    shared()
        .keep_warm(mesh_peers, KEEP_WARM_EVERY, shutdown)
        .await;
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
            entries: Entries::default(),
            in_background: Arc::default(),
            capabilities: CapabilityCache::default(),
            fresh_for,
            retry_after_failure,
            keep_last_good_for,
            offline_after: OFFLINE_AFTER,
            inline: INLINE,
            background: BACKGROUND,
        }
    }

    /// Use these budgets for refreshes the picker waits on and for mesh
    /// peers' background refreshes.
    #[cfg(test)]
    fn with_budgets(mut self, inline: Budget, background: Budget) -> Self {
        self.inline = inline;
        self.background = background;
        self
    }

    /// Wait until no background refresh is under way.
    #[cfg(test)]
    async fn settle(&self) {
        while !self
            .in_background
            .lock()
            .expect("discovery cache poisoned")
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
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
    ///
    /// A local endpoint is refreshed while the caller waits, within
    /// [`INLINE`]. A mesh peer that already has a listing (or a refresh under
    /// way) is refreshed in the background within [`BACKGROUND`] and its
    /// listing is served at once; one that misses the inline budget on its
    /// first ask is retried in the background too.
    pub(super) async fn discovered(
        &self,
        sources: &[LocalModelSource],
    ) -> Vec<DiscoveredLocalModels> {
        let mut refreshes = tokio::task::JoinSet::new();
        for (index, source) in sources.iter().enumerate() {
            if !self.needs_refresh(source) {
                continue;
            }
            if source.provider == ProviderId::Mesh
                && (self.usable(source).is_some() || self.refreshing_in_background(source))
            {
                self.refresh_in_background(source);
                continue;
            }
            let client = self.client.clone();
            let source = source.clone();
            let capabilities = self.capabilities.clone();
            let budget = self.inline;
            refreshes.spawn(async move {
                (
                    index,
                    fetch_tool_capable_models(&client, &source, &capabilities, budget).await,
                )
            });
        }
        while let Some(joined) = refreshes.join_next().await {
            if let Ok((index, refresh)) = joined {
                let missed = !matches!(refresh, Refresh::Listed(_));
                store(&self.entries, &sources[index], refresh);
                if missed && sources[index].provider == ProviderId::Mesh {
                    self.refresh_in_background(&sources[index]);
                }
            }
        }
        sources
            .iter()
            .filter_map(|source| {
                let (listing, reachable) = self.usable(source)?;
                Some(DiscoveredLocalModels {
                    provider: source.provider.as_str().into(),
                    base_url: source.base_url.clone(),
                    models: listing.models,
                    ollama_tags: listing.ollama_tags,
                    reachable,
                })
            })
            .collect()
    }

    /// Every `every` until `shutdown`, refresh each source `mesh_peers` names
    /// whose listing is due, as a picker read would.
    async fn keep_warm<F, Fut>(&self, mesh_peers: F, every: Duration, shutdown: CancellationToken)
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Vec<LocalModelSource>>,
    {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = tick.tick() => {}
            }
            let sources = mesh_peers().await;
            if !sources.is_empty() {
                self.discovered(&sources).await;
            }
        }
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

    fn refreshing_in_background(&self, source: &LocalModelSource) -> bool {
        self.in_background
            .lock()
            .expect("discovery cache poisoned")
            .contains(&key(source))
    }

    /// Start a background refresh of `source` unless one is under way.
    fn refresh_in_background(&self, source: &LocalModelSource) {
        /// Clears the in-flight mark however the task ends.
        struct InFlight(Arc<Mutex<HashSet<SourceKey>>>, SourceKey);
        impl Drop for InFlight {
            fn drop(&mut self) {
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&self.1);
            }
        }
        let source_key = key(source);
        if !self
            .in_background
            .lock()
            .expect("discovery cache poisoned")
            .insert(source_key.clone())
        {
            return;
        }
        let in_flight = InFlight(self.in_background.clone(), source_key);
        let client = self.client.clone();
        let entries = self.entries.clone();
        let capabilities = self.capabilities.clone();
        let budget = self.background;
        let source = source.clone();
        tokio::spawn(async move {
            let _in_flight = in_flight;
            let refresh = fetch_tool_capable_models(&client, &source, &capabilities, budget).await;
            store(&entries, &source, refresh);
        });
    }

    /// The listing to serve for `source` and whether it answered within
    /// [`OFFLINE_AFTER`]. A mesh peer's last good listing never expires.
    fn usable(&self, source: &LocalModelSource) -> Option<(Listing, bool)> {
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

/// Record what one refresh of `source` learned.
fn store(entries: &Mutex<HashMap<SourceKey, Entry>>, source: &LocalModelSource, refresh: Refresh) {
    let now = Instant::now();
    let mut entries = entries.lock().expect("discovery cache poisoned");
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

fn key(source: &LocalModelSource) -> SourceKey {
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
/// capability lookups that follow share what is left of `budget.refresh`.
async fn fetch_tool_capable_models(
    client: &reqwest::Client,
    source: &LocalModelSource,
    cache: &CapabilityCache,
    budget: Budget,
) -> Refresh {
    let started = Instant::now();
    let base = source.base_url.trim().trim_end_matches('/');
    let bearer = source.bearer.as_ref().map(|secret| secret.expose());
    let mut request = client.get(format!("{base}/models")).timeout(budget.request);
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
    let unfiltered = || Listing {
        models: models.iter().map(|(id, _)| id.clone()).collect(),
        ..Listing::default()
    };

    // Ollama serves its native API beside `/v1`; `/api/show` reports each
    // model's capabilities. llama.cpp has no such endpoint, and neither does
    // an arbitrary compatible gateway, so everything they list is offered.
    if source.provider == ProviderId::LlamaCpp {
        return Refresh::Listed(unfiltered());
    }
    let Some(root) = base.strip_suffix("/v1") else {
        return Refresh::Listed(unfiltered());
    };
    if models.is_empty() {
        return Refresh::Listed(Listing::default());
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

    let remaining = budget.refresh.saturating_sub(started.elapsed());
    let lookups = async {
        // With nothing cached for this endpoint, one probe decides whether it
        // has a capability endpoint at all, so a gateway listing hundreds of
        // models is asked exactly once.
        if capabilities.iter().all(Option::is_none) {
            match show_capabilities(client, budget.request, root, bearer, &models[0].0).await {
                Capabilities::NoEndpoint => return Some(Refresh::Listed(unfiltered())),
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
                        show_capabilities(&client, budget.request, &root, bearer.as_deref(), &id)
                            .await,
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
    let tags = tokio::time::timeout(remaining, ollama_tags(client, budget.request, root, bearer));
    let (lookups, tags) = tokio::join!(tokio::time::timeout(remaining, lookups), tags);
    let tags = tags.ok().flatten().unwrap_or_default();
    match lookups {
        Ok(Some(Refresh::Listed(listing))) => return Refresh::Listed(listing.with_tags(tags)),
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
    let listing = Listing {
        models: models
            .into_iter()
            .zip(capabilities)
            .filter(|(_, capabilities)| {
                capabilities
                    .as_ref()
                    .is_some_and(|known| known.iter().any(|capability| capability == "tools"))
            })
            .map(|((id, _), _)| id)
            .collect(),
        ..Listing::default()
    };
    Refresh::Listed(listing.with_tags(tags))
}

#[derive(serde::Deserialize)]
struct OllamaTags {
    models: Vec<OllamaTag>,
}

#[derive(serde::Deserialize)]
struct OllamaTag {
    name: String,
    digest: String,
}

async fn ollama_tags(
    client: &reqwest::Client,
    timeout: Duration,
    root: &str,
    bearer: Option<&str>,
) -> Option<Vec<OllamaTag>> {
    let mut request = client.get(format!("{root}/api/tags")).timeout(timeout);
    if let Some(bearer) = bearer {
        request = request.bearer_auth(bearer);
    }
    let mut tags = request
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json::<OllamaTags>()
        .await
        .ok()?
        .models;
    let mut seen = HashSet::new();
    tags.retain(|tag| {
        !tag.digest.is_empty()
            && ocean_providers::is_local_model_name(&tag.name)
            && seen.insert(tag.name.clone())
    });
    Some(tags)
}

async fn show_capabilities(
    client: &reqwest::Client,
    timeout: Duration,
    root: &str,
    bearer: Option<&str>,
    model: &str,
) -> Capabilities {
    let mut request = client
        .post(format!("{root}/api/show"))
        .timeout(timeout)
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
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::Arc;

    /// A stub endpoint. `capabilities` maps a model id to what `/api/show`
    /// reports; `None` serves no `/api/show` at all (the llama.cpp shape).
    pub(crate) struct StubEndpoint {
        pub(crate) base_url: String,
        pub(crate) list_requests: Arc<AtomicUsize>,
        pub(crate) show_requests: Arc<AtomicUsize>,
        /// How long `/v1/models` takes to answer, in milliseconds.
        pub(crate) listing_delay_ms: Arc<AtomicU64>,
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
        stub_endpoint_on("127.0.0.1:0", models, capabilities, &[], None).await
    }

    /// A stub on `address`; `/api/show` never answers for `unreachable` models.
    pub(crate) async fn stub_endpoint_on(
        address: &str,
        models: &[&str],
        capabilities: Option<&[(&str, &[&str])]>,
        unreachable: &[&str],
        tags: Option<&[(&str, &str)]>,
    ) -> StubEndpoint {
        let list_requests = Arc::new(AtomicUsize::new(0));
        let show_requests = Arc::new(AtomicUsize::new(0));
        let listing = json!({
            "object": "list",
            "data": models.iter().map(|id| json!({"id": id, "object": "model"})).collect::<Vec<_>>(),
        });
        let listing_delay_ms = Arc::new(AtomicU64::new(0));
        let counter = list_requests.clone();
        let delay = listing_delay_ms.clone();
        let mut app = Router::new().route(
            "/v1/models",
            get(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                let listing = listing.clone();
                let delay = Duration::from_millis(delay.load(Ordering::SeqCst));
                async move {
                    tokio::time::sleep(delay).await;
                    Json(listing)
                }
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
        if let Some(tags) = tags {
            let tags = json!({
                "models": tags.iter().map(|(name, digest)| json!({
                    "name": name, "model": name, "digest": digest
                })).collect::<Vec<_>>()
            });
            app = app.route("/api/tags", get(move || async move { Json(tags) }));
            app = app.route(
                "/v1/chat/completions",
                post(move |Json(request): Json<serde_json::Value>| async move {
                    let model = request["model"].as_str().unwrap();
                    let chunk = json!({
                        "choices": [{"index": 0, "delta": {"content": model}, "finish_reason": "stop"}]
                    });
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                    )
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
            listing_delay_ms,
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

    pub(crate) const STUDIO_TAGS: [(&str, &str); 11] = [
        ("hf.co/mradermacher/UI-TARS-1.5-7B-GGUF:Q8_0", "ui-tars"),
        ("ui-tars-1.5:7b-q8", "ui-tars"),
        ("glm-4.7-flash-heretic:q4-k-m", "glm"),
        (
            "hf.co/bartowski/jtl11_GLM-4.7-Flash-heretic-GGUF:Q4_K_M",
            "glm",
        ),
        ("qwen4-uncensored:35b-a3b-q4km", "qwen4"),
        (
            "hf.co/OpenUncensored/Qwen4-35B-A3B-Uncensored-GGUF:Q4_K_M",
            "qwen4",
        ),
        ("qwen38-oblit:27b-q4km", "qwen38"),
        ("hf.co/OBLITERATUS/Qwen3.8-27B-OBLITERATED:Q4_K_M", "qwen38"),
        ("qwen3.8:27b-nvfp4", "qwen3.8-nvfp4"),
        ("inkling-2-mini:26b-a5b-nvfp4", "inkling"),
        ("mimo-v2.6:9b-nvfp4", "mimo"),
    ];

    pub(crate) async fn studio_endpoint() -> StubEndpoint {
        let mut models = STUDIO_TAGS.map(|(tag, _)| tag).to_vec();
        let mut capabilities: Vec<_> = models
            .iter()
            .map(|&tag| (tag, &["completion", "tools"][..]))
            .collect();
        models.push("embeddinggemma-2:740m");
        capabilities.push(("embeddinggemma-2:740m", &["embedding"]));
        stub_endpoint_on(
            "127.0.0.1:0",
            &models,
            Some(&capabilities),
            &[],
            Some(&STUDIO_TAGS),
        )
        .await
    }

    #[tokio::test]
    async fn ollama_digests_group_picker_entries_and_preserve_selections() {
        let stub = studio_endpoint().await;
        let sources = [source(ProviderId::Ollama, &stub.base_url)];
        let found = cache(Duration::from_secs(60)).discovered(&sources).await;
        let mut env = ocean_providers::ProviderEnv::default();
        env.vars
            .insert("OCEAN_OLLAMA_BASE_URL".into(), stub.base_url.clone());
        let routes = ocean_providers::discovered_model_routes(&env, &found);
        assert_eq!(routes.len(), 7);
        assert_eq!(routes[0].id, "ollama/ui-tars-1.5:7b-q8");
        assert_eq!(routes[0].label, "UI TARS 1.5 7B · Q8_0 · Local");
        assert_eq!(found[0].models.len(), STUDIO_TAGS.len());
    }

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
                ollama_tags: BTreeMap::new(),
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
        assert!(found[0].ollama_tags.is_empty());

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
                ollama_tags: BTreeMap::new(),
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
            discovery.settle().await;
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
        let short = Budget {
            request: Duration::from_millis(300),
            refresh: Duration::from_millis(600),
        };
        let discovery = cache(Duration::ZERO).with_budgets(INLINE, short);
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
                    stub_endpoint_on(
                        &address,
                        &models,
                        Some(&capabilities),
                        &["qwen3.9:32b"],
                        None,
                    )
                    .await,
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let busy = busy.expect("the stub address is free again");

        let started = Instant::now();
        assert_eq!(discovery.discovered(&sources).await, up);
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "nothing waits on the peer"
        );
        discovery.settle().await;
        let (models, reachable) = discovery.usable(&sources[0]).expect("still listed");
        assert_eq!(models.models, up[0].models, "the last good listing stands");
        assert!(reachable, "and the peer stays ready");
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
    async fn a_quiet_daemon_reports_its_mesh_peer_as_it_is() {
        let stub = stub_endpoint(&OLLAMA_MODELS, Some(&OLLAMA_CAPABILITIES)).await;
        let sources = vec![source(ProviderId::Mesh, &stub.base_url)];
        let discovery = Arc::new(
            LocalModelDiscovery::new(
                Duration::from_millis(50),
                Duration::ZERO,
                Duration::from_secs(300),
            )
            .with_offline_after(Duration::from_millis(300)),
        );
        let shutdown = CancellationToken::new();
        let warm = tokio::spawn({
            let discovery = discovery.clone();
            let sources = sources.clone();
            let shutdown = shutdown.clone();
            async move {
                let mesh_peers = move || {
                    let sources = sources.clone();
                    async move { sources }
                };
                discovery
                    .keep_warm(mesh_peers, Duration::from_millis(20), shutdown)
                    .await;
            }
        });

        // Nobody reads for three offline windows.
        tokio::time::sleep(Duration::from_millis(900)).await;
        let (listing, reachable) = discovery.usable(&sources[0]).expect("listed");
        assert_eq!(listing.models.len(), 2);
        assert!(
            reachable,
            "a quiet daemon still reports an answering peer ready"
        );

        stub.stop();
        tokio::time::sleep(Duration::from_millis(900)).await;
        let (_, reachable) = discovery.usable(&sources[0]).expect("still listed");
        assert!(!reachable, "...and a silent one unavailable");

        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), warm)
            .await
            .expect("the timer stops on shutdown")
            .unwrap();
    }

    #[tokio::test]
    async fn a_mesh_peer_is_refreshed_without_waiting_on_it() {
        let stub = stub_endpoint(&OLLAMA_MODELS, Some(&OLLAMA_CAPABILITIES)).await;
        let sources = [source(ProviderId::Mesh, &stub.base_url)];
        let discovery = cache(Duration::ZERO);
        let up = discovery.discovered(&sources).await;
        assert!(up[0].reachable);

        // Far slower than the inline budget, well within the background one.
        stub.listing_delay_ms.store(2_000, Ordering::SeqCst);
        for _ in 0..3 {
            let started = Instant::now();
            assert_eq!(discovery.discovered(&sources).await, up);
            assert!(started.elapsed() < Duration::from_millis(100));
        }
        discovery.settle().await;
        assert_eq!(
            stub.list_requests.load(Ordering::SeqCst),
            2,
            "one background refresh at a time"
        );
        assert_eq!(discovery.discovered(&sources).await, up);
    }

    #[tokio::test]
    async fn a_slow_mesh_peer_is_listed_after_a_patient_retry() {
        let stub = stub_endpoint(&OLLAMA_MODELS, Some(&OLLAMA_CAPABILITIES)).await;
        stub.listing_delay_ms.store(400, Ordering::SeqCst);
        let sources = [source(ProviderId::Mesh, &stub.base_url)];
        let inline = Budget {
            request: Duration::from_millis(100),
            refresh: Duration::from_millis(200),
        };
        let discovery = cache(Duration::from_secs(60)).with_budgets(inline, BACKGROUND);

        let started = Instant::now();
        assert!(
            discovery.discovered(&sources).await.is_empty(),
            "the first ask cannot wait for this peer"
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        discovery.settle().await;
        let found = discovery.discovered(&sources).await;
        assert_eq!(found[0].models, ["qwen3.8:27b-nvfp4", "mimo-v2.6:9b-nvfp4"]);
        assert!(found[0].reachable);
    }

    #[tokio::test]
    async fn a_local_endpoint_is_still_refreshed_inline() {
        let stub = stub_endpoint(&["seatC"], None).await;
        let sources = [source(ProviderId::LlamaCpp, &stub.base_url)];
        let discovery = cache(Duration::ZERO);
        discovery.discovered(&sources).await;
        discovery.discovered(&sources).await;
        assert_eq!(stub.list_requests.load(Ordering::SeqCst), 2);
        assert!(discovery.in_background.lock().unwrap().is_empty());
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
