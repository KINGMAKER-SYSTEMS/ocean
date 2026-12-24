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
//! `created` stamp and Ollama weights digest, so a refresh asks only about
//! models it has not seen at the currently served build.
//!
//! A running daemon re-lists its mesh peers on a timer
//! ([`keep_mesh_peers_warm`]), so readiness stays current while nobody opens
//! the picker: the first read after a quiet minute reports the peer as it is.
//! Each peer's standing is on `/metrics` ([`mesh_peer_health`]), and the log
//! says when a peer stops answering and when it answers again.

use ocean_protocol::local_context::{
    canonical_ollama_name, configured_ollama_context, llama_cpp_context, llama_cpp_props,
    llama_cpp_vision, metadata, ollama_runner_context, ollama_runner_matches,
    ollama_running_models, served_ollama_quantization,
};
use ocean_providers::{
    token_count, DiscoveredLocalModels, ListedModel, LocalModelSource, LocalModelState, MeshPeer,
    ProviderId,
};
use serde_json::Value;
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
/// Models asked at once while no lookup on an endpoint has answered.
const FIRST_PROBES: usize = 4;
/// Further models asked, one per failed lookup, while none has answered.
const UNDECIDED_PROBES: usize = 4;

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
    /// When the endpoint was first asked: a peer that never answered counts
    /// its silence from here.
    first_asked: Instant,
    checked_at: Instant,
    refresh_failed: bool,
    /// When the endpoint last answered its listing.
    last_answered: Option<Instant>,
    last_good: Option<(Instant, Listing)>,
    /// What the endpoint listed in its latest answer when that answer could
    /// not be fully verified; `None` once a listing is verified. The last good
    /// listing is served only for these models, so a model the endpoint
    /// stopped listing stops routing, and comes back when it is listed again.
    listed_unverified: Option<(Instant, Served)>,
    /// When the refresh behind `last_good` was asked: a verified listing
    /// asked before it is older news and ignored.
    good_asked_at: Option<Instant>,
    /// When the refresh behind the newest answer was asked: an answer or a
    /// silence asked before it leaves the refresh state alone.
    answer_asked_at: Option<Instant>,
    /// The log has said this mesh peer stopped answering, and not yet that it
    /// answers again.
    reported_silent: bool,
    /// A mesh peer also serves what an unverified answer proved.
    mesh_peer: bool,
}

impl Entry {
    /// The last good listing, less any model the endpoint no longer lists.
    /// A mesh peer, whose listing never expires, also serves each model the
    /// latest unverified answer proved calls tools (by its own lookup), so a
    /// model whose lookup keeps failing cannot hide the rest from a daemon
    /// started since, nor a model added since; and a model it lists but
    /// neither routes nor found without tools (here, or in the verified
    /// listing) is unverified: neither routed nor refused. An answer that
    /// proved nothing serves nothing.
    fn serving(&self) -> Option<(Instant, Listing)> {
        let proven = self.listed_unverified.as_ref().filter(|_| self.mesh_peer);
        let (listed_at, mut listing) = match (&self.last_good, proven) {
            (Some((listed_at, listing)), _) => (*listed_at, listing.clone()),
            // An answer that proved nothing gives nothing to serve, or refuse.
            (None, Some((asked_at, served)))
                if served
                    .models
                    .values()
                    .any(|model| model.tools == Some(true)) =>
            {
                (*asked_at, Listing::default())
            }
            (None, _) => return None,
        };
        if let Some((_, served)) = &self.listed_unverified {
            listing.retain_served(served);
        }
        if let Some((_, served)) = proven {
            listing.absorb(Listing::proven(served));
            listing.unverified = served
                .tools()
                .into_iter()
                .filter(|(id, tools)| {
                    *tools != Some(false)
                        && !listing.models.iter().any(|model| model == id)
                        && !listing.without_tools.iter().any(|model| model == id)
                })
                .map(|(id, _)| id.to_string())
                .collect();
        }
        Some((listed_at, listing))
    }
}

#[derive(Clone, Default)]
struct Listing {
    models: Vec<String>,
    ollama_tags: BTreeMap<String, String>,
    served_quants: BTreeMap<String, String>,
    reported_digests: BTreeMap<String, String>,
    local: BTreeMap<String, LocalModelState>,
    listed: BTreeMap<String, ListedModel>,
    configured_contexts: BTreeMap<String, u32>,
    /// Listed models this listing neither routes nor found without tools.
    unverified: Vec<String>,
    /// Models whose own lookup, in this verified listing, showed no tools.
    without_tools: Vec<String>,
}

impl Listing {
    /// What an unverified answer proved: each model whose own lookup shows
    /// it calls tools, with what that lookup and `/api/tags` said of it. A
    /// model known only through weights it shares waits for a verified
    /// listing, since discovery can veto, never invent, a route.
    fn proven(served: &Served) -> Self {
        let mut listing = Listing::default();
        for (id, model) in &served.models {
            if model.tools != Some(true) {
                continue;
            }
            listing.models.push(id.clone());
            if let Some(digest) = &model.digest {
                listing.reported_digests.insert(id.clone(), digest.clone());
                if served.tags_answered {
                    listing.ollama_tags.insert(id.clone(), digest.clone());
                }
            }
            if let Some(quantization) = &model.quantization {
                listing
                    .served_quants
                    .insert(id.clone(), quantization.clone());
            }
            if let Some(context) = model.context {
                listing.configured_contexts.insert(id.clone(), context);
                listing.local.entry(id.clone()).or_default().context_window = Some(context);
            }
            if model.vision.is_some() {
                listing.local.entry(id.clone()).or_default().vision = model.vision;
            }
            if let Some(size) = model.size {
                listing.local.entry(id.clone()).or_default().size_bytes = Some(size);
            }
        }
        listing
    }

    /// Add each model `proven` routes that this listing does not, with what
    /// was learned of it.
    fn absorb(&mut self, mut proven: Listing) {
        for id in proven.models {
            if self.models.contains(&id) {
                continue;
            }
            if let Some(digest) = proven.ollama_tags.remove(&id) {
                self.ollama_tags.insert(id.clone(), digest);
            }
            if let Some(digest) = proven.reported_digests.remove(&id) {
                self.reported_digests.insert(id.clone(), digest);
            }
            if let Some(quantization) = proven.served_quants.remove(&id) {
                self.served_quants.insert(id.clone(), quantization);
            }
            if let Some(context) = proven.configured_contexts.remove(&id) {
                self.configured_contexts.insert(id.clone(), context);
            }
            if let Some(state) = proven.local.remove(&id) {
                self.local.insert(id.clone(), state);
            }
            self.models.push(id);
        }
        self.share_quants();
    }

    /// Keep only what the endpoint serves now. A model this refresh found no
    /// longer calls tools (itself, or the weights it is tagged on) stops
    /// routing; one whose lookup has not completed is unknown, not absent, and
    /// routes on. A model on new weights forgets what was learned of the old
    /// ones; what this refresh learned of a kept model replaces the old. While
    /// `/api/tags` is unknown, the last known aliases of a kept model that
    /// still calls tools stay.
    fn retain_served(&mut self, served: &Served) {
        let calls_tools = served.tools();
        let mut kept: HashSet<String> = HashSet::new();
        let mut without_tools: HashSet<&String> = HashSet::new();
        // Neither routed nor refused, whatever the older listing said.
        let mut without_information: Vec<&String> = Vec::new();
        let mut moved: Vec<(String, String)> = Vec::new();
        for (id, model) in &served.models {
            let tools = calls_tools.get(id.as_str()).copied().flatten();
            let checked = self
                .reported_digests
                .get(id)
                .or_else(|| self.ollama_tags.get(id));
            if let (Some(now), Some(was)) = (&model.digest, checked) {
                if now != was {
                    moved.push((id.clone(), now.clone()));
                }
            }
            if tools == Some(false) {
                without_tools.insert(id);
            } else if model.no_information {
                without_information.push(id);
            }
            kept.insert(id.clone());
        }
        if !served.tags_answered {
            let weights: HashSet<&String> = kept
                .iter()
                .filter(|id| !without_tools.contains(id) && !without_information.contains(id))
                .filter_map(|id| self.ollama_tags.get(id))
                .collect();
            let aliases: Vec<String> = self
                .ollama_tags
                .iter()
                .filter(|(name, digest)| {
                    weights.contains(digest) && !without_information.contains(name)
                })
                .map(|(name, _)| name.clone())
                .collect();
            kept.extend(aliases);
        }
        let no_information = |id: &String| without_information.contains(&id);
        self.models
            .retain(|id| kept.contains(id) && !without_tools.contains(id) && !no_information(id));
        self.ollama_tags.retain(|id, _| {
            kept.contains(id) && !without_tools.contains(id) && !no_information(id)
        });
        self.served_quants.retain(|id, _| kept.contains(id));
        self.reported_digests.retain(|id, _| kept.contains(id));
        self.local.retain(|id, _| kept.contains(id));
        self.configured_contexts.retain(|id, _| kept.contains(id));
        self.without_tools.retain(|id| {
            kept.contains(id) && !moved.iter().any(|(moved, _)| moved == id) && !no_information(id)
        });
        self.unverified
            .retain(|id| kept.contains(id) && !without_tools.contains(id));
        for id in without_information {
            if !self.unverified.contains(id) {
                self.unverified.push(id.clone());
            }
        }
        // What was learned of the old weights does not describe new ones.
        for (id, digest) in moved {
            self.served_quants.remove(&id);
            self.configured_contexts.remove(&id);
            if let Some(state) = self.local.get_mut(&id) {
                *state = LocalModelState::default();
            }
            if let Some(tagged) = self.ollama_tags.get_mut(&id) {
                tagged.clone_from(&digest);
            }
            if let Some(reported) = self.reported_digests.get_mut(&id) {
                *reported = digest;
            }
        }
        // What this refresh did learn holds whether or not the weights moved
        // (`/api/tags` may not have said).
        for (id, model) in &served.models {
            if !kept.contains(id) {
                continue;
            }
            if let Some(quantization) = &model.quantization {
                self.served_quants.insert(id.clone(), quantization.clone());
            }
            if let Some(context) = model.context {
                self.configured_contexts.insert(id.clone(), context);
                self.local.entry(id.clone()).or_default().context_window = Some(context);
            }
            if model.vision.is_some() {
                self.local.entry(id.clone()).or_default().vision = model.vision;
            }
            if let Some(size) = model.size {
                self.local.entry(id.clone()).or_default().size_bytes = Some(size);
            }
        }
        self.share_quants();
    }

    fn discovered(self, source: &LocalModelSource, reachable: bool) -> DiscoveredLocalModels {
        DiscoveredLocalModels {
            provider: source.provider.as_str().into(),
            base_url: source.base_url.clone(),
            models: self.models,
            ollama_tags: self.ollama_tags,
            served_quants: self.served_quants,
            local: self.local,
            listed: self.listed,
            configured_contexts: self.configured_contexts,
            unverified: self.unverified,
            reachable,
        }
    }

    fn with_ollama(mut self, tags: Vec<OllamaTag>, ps: Option<&Value>) -> Self {
        let served: HashSet<_> = self.models.iter().cloned().collect();
        let digests: HashSet<_> = tags
            .iter()
            .filter(|tag| served.contains(&tag.name) && !tag.digest.is_empty())
            .map(|tag| tag.digest.as_str())
            .collect();
        for tag in &tags {
            let grouped = digests.contains(tag.digest.as_str());
            if grouped {
                self.ollama_tags
                    .insert(tag.name.clone(), tag.digest.clone());
                if !served.contains(&tag.name) {
                    self.models.push(tag.name.clone());
                }
            }
            if grouped || served.contains(&tag.name) {
                if let Some(size) = tag.size {
                    self.local.entry(tag.name.clone()).or_default().size_bytes = Some(size);
                }
            }
        }
        let running = ps.and_then(ollama_running_models);
        for id in &self.models {
            if let Some(running) = running {
                let state = self.local.entry(id.clone()).or_default();
                let runner = running
                    .iter()
                    .find(|entry| ollama_runner_matches(entry, id));
                state.loaded = Some(runner.is_some());
                state.expires_at = runner
                    .and_then(|entry| entry["expires_at"].as_str())
                    .map(str::to_owned);
                state.context_window = runner
                    .and_then(ollama_runner_context)
                    .or(state.context_window);
            }
        }
        self.finish()
    }

    fn finish(mut self) -> Self {
        self.share_quants();
        self
    }

    /// An alias without a quantization of its own takes its sibling's on the
    /// same weights.
    fn share_quants(&mut self) {
        let reported = self.served_quants.clone();
        for (tag, digest) in &self.ollama_tags {
            if self.reported_digests.get(tag) != Some(digest) || reported.contains_key(tag) {
                continue;
            }
            if let Some(quant) = reported.iter().find_map(|(sibling, quant)| {
                (self.reported_digests.get(sibling) == Some(digest)
                    && self.ollama_tags.get(sibling) == Some(digest))
                .then_some(quant)
            }) {
                self.served_quants.insert(tag.clone(), quant.clone());
            }
        }
    }
}

/// What an endpoint serves now, from a refresh that could not verify every
/// model.
struct Served {
    /// Each model it serves (every `/v1/models` id, and each `/api/tags`
    /// alias sharing a listed model's weights), with what this refresh knows
    /// of it.
    models: BTreeMap<String, ServedModel>,
    /// Whether `/api/tags` answered. Without it, an alias `/v1/models` leaves
    /// out cannot be told from a removed tag.
    tags_answered: bool,
}

impl Served {
    /// Whether each served model calls tools: its own lookup, else what is
    /// known of the weights it shares; `None` when neither says.
    fn tools(&self) -> BTreeMap<&str, Option<bool>> {
        let mut weights_call_tools: HashMap<&str, bool> = HashMap::new();
        for model in self.models.values() {
            if let (Some(digest), Some(tools)) = (&model.digest, model.tools) {
                *weights_call_tools.entry(digest.as_str()).or_insert(tools) |= tools;
            }
        }
        self.models
            .iter()
            .map(|(id, model)| {
                let tools = model.tools.or_else(|| {
                    let digest = model.digest.as_deref()?;
                    weights_call_tools.get(digest).copied()
                });
                (id.as_str(), tools)
            })
            .collect()
    }
}

/// One model an endpoint serves, as an unverified refresh saw it.
#[derive(Default)]
struct ServedModel {
    /// The weights digest `/api/tags` reported for it.
    digest: Option<String>,
    /// Whether it calls tools, when its capabilities are known for these
    /// weights.
    tools: Option<bool>,
    /// Its quantization and context, when its lookup completed.
    quantization: Option<String>,
    context: Option<u32>,
    /// Whether it takes images, when its lookup completed.
    vision: Option<bool>,
    /// Its size on disk, when `/api/tags` reported it.
    size: Option<u64>,
    /// Its lookup said there is no capability information for it: listed
    /// unverified, not routed on an older verdict.
    no_information: bool,
}

/// What one refresh learned about an endpoint.
enum Refresh {
    /// The endpoint answered and every listed model was checked: the
    /// tool-capable models it serves.
    Listed(Listing),
    /// The endpoint answered its listing, but not every capability lookup
    /// completed. A model it still serves is not proven absent, so the last
    /// good listing stands for it; one it no longer serves stops routing.
    Unverified(Served),
    /// The endpoint's listing could not be read.
    Unreachable,
}

/// `(provider, base url, model id, listed created stamp, weights digest)`.
type CapabilityKey = (String, String, String, Option<i64>, Option<String>);
/// Capabilities each endpoint reported per model. A model's capabilities do not
/// change while its listed `created` stamp and weights digest stay the same.
type CapabilityCache = Arc<Mutex<HashMap<CapabilityKey, ShowMetadata>>>;

#[derive(Clone)]
struct ShowMetadata {
    capabilities: Vec<String>,
    context: Option<u32>,
    quantization: Option<String>,
}

impl ShowMetadata {
    fn calls_tools(&self) -> bool {
        self.capabilities
            .iter()
            .any(|capability| capability == "tools")
    }

    fn sees_images(&self) -> bool {
        self.capabilities
            .iter()
            .any(|capability| capability == "vision")
    }
}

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

/// How one configured mesh peer stands, as `/metrics` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MeshPeerHealth {
    /// The peer's name in `OCEAN_MESH_PEERS`.
    pub(super) name: String,
    /// It answered its listing within [`OFFLINE_AFTER`], so its models route.
    pub(super) up: bool,
    /// Models its last good listing puts in the picker: tags serving the
    /// same weights count once.
    pub(super) models: usize,
    /// Time since it last answered its listing; `None` if it never has.
    pub(super) since_answer: Option<Duration>,
}

/// How each configured mesh peer stands, in configuration order. Reads the
/// discovery cache only: it never asks a peer.
pub(super) fn mesh_peer_health() -> Vec<MeshPeerHealth> {
    let configured = std::env::var(ocean_providers::MESH_PEERS_ENV).unwrap_or_default();
    shared().peer_health(&ocean_providers::parse_mesh_peers(&configured).0)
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
                let asked_at = Instant::now();
                (
                    index,
                    asked_at,
                    fetch_tool_capable_models(&client, &source, &capabilities, budget).await,
                )
            });
        }
        while let Some(joined) = refreshes.join_next().await {
            if let Ok((index, asked_at, refresh)) = joined {
                let missed = !matches!(refresh, Refresh::Listed(_));
                store(
                    &self.entries,
                    &sources[index],
                    refresh,
                    asked_at,
                    self.offline_after,
                );
                if missed && sources[index].provider == ProviderId::Mesh {
                    self.refresh_in_background(&sources[index]);
                }
            }
        }
        sources
            .iter()
            .filter_map(|source| {
                let (listing, reachable) = self.usable(source)?;
                Some(listing.discovered(source, reachable))
            })
            .collect()
    }

    /// Fetch a new listing after a model mutation, even while the cache is fresh.
    pub(super) async fn refresh_now(&self, source: &LocalModelSource) {
        let asked_at = Instant::now();
        let refresh =
            fetch_tool_capable_models(&self.client, source, &self.capabilities, self.background)
                .await;
        store(&self.entries, source, refresh, asked_at, self.offline_after);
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

    fn peer_health(&self, peers: &[MeshPeer]) -> Vec<MeshPeerHealth> {
        let entries = self.entries.lock().expect("discovery cache poisoned");
        peers
            .iter()
            .map(|peer| {
                let source = LocalModelSource {
                    provider: ProviderId::Mesh,
                    base_url: peer.base_url.clone(),
                    bearer: None,
                };
                let entry = entries.get(&key(&source));
                let since_answer = entry
                    .and_then(|entry| entry.last_answered)
                    .map(|at| at.elapsed());
                MeshPeerHealth {
                    name: peer.name.clone(),
                    up: since_answer.is_some_and(|since| since <= self.offline_after),
                    models: entry.and_then(Entry::serving).map_or(0, |(_, listing)| {
                        listing.discovered(&source, true).picker_model_count()
                    }),
                    since_answer,
                }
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
        let offline_after = self.offline_after;
        let source = source.clone();
        tokio::spawn(async move {
            let _in_flight = in_flight;
            let asked_at = Instant::now();
            let refresh = fetch_tool_capable_models(&client, &source, &capabilities, budget).await;
            store(&entries, &source, refresh, asked_at, offline_after);
        });
    }

    /// The listing to serve for `source` and whether it answered within
    /// [`OFFLINE_AFTER`]. A mesh peer's last good listing never expires.
    fn usable(&self, source: &LocalModelSource) -> Option<(Listing, bool)> {
        let entries = self.entries.lock().expect("discovery cache poisoned");
        let entry = entries.get(&key(source))?;
        let (listed_at, mut listing) = entry.serving()?;
        let keep =
            source.provider == ProviderId::Mesh || listed_at.elapsed() <= self.keep_last_good_for;
        let reachable = entry
            .last_answered
            .is_some_and(|at| at.elapsed() <= self.offline_after);
        keep.then(|| {
            if entry.refresh_failed || !reachable {
                for (id, state) in &mut listing.local {
                    state.loaded = None;
                    state.expires_at = None;
                    state.context_window = listing.configured_contexts.get(id).copied();
                }
            }
            (listing, reachable)
        })
    }
}

/// Record what one refresh of `source` learned.
/// Record what a refresh of `source`, asked at `asked_at`, learned. A mesh
/// peer silent past `offline_after` (since its last answer, or since it was
/// first asked) is logged once, and again when it next answers.
fn store(
    entries: &Mutex<HashMap<SourceKey, Entry>>,
    source: &LocalModelSource,
    refresh: Refresh,
    asked_at: Instant,
    offline_after: Duration,
) {
    let now = Instant::now();
    let mut entries = entries.lock().expect("discovery cache poisoned");
    let entry = entries.entry(key(source)).or_insert(Entry {
        first_asked: now,
        checked_at: now,
        refresh_failed: false,
        last_answered: None,
        last_good: None,
        listed_unverified: None,
        good_asked_at: None,
        answer_asked_at: None,
        reported_silent: false,
        mesh_peer: source.provider == ProviderId::Mesh,
    });
    // Concurrent refreshes can land out of order. An answer that lands shows
    // the endpoint answered then. Whether the refresh failed is set by what
    // was asked no earlier than the newest answer that landed: a timeout asked
    // before it, or an answer asked before it, is older news.
    let answered = !matches!(refresh, Refresh::Unreachable);
    if entry.answer_asked_at.is_none_or(|at| at <= asked_at) {
        if answered {
            entry.answer_asked_at = Some(asked_at);
        }
        entry.checked_at = now;
        entry.refresh_failed = !matches!(refresh, Refresh::Listed(_));
    }
    let mesh = source.provider == ProviderId::Mesh;
    if answered {
        if mesh && entry.reported_silent {
            tracing::info!(
                base_url = %source.base_url,
                "mesh peer answers again; its models route"
            );
        }
        entry.reported_silent = false;
        entry.last_answered = Some(now);
    } else if mesh && !entry.reported_silent {
        // A peer slow to answer its first, inline-budget ask gets a patient
        // retry; only silence past the offline window is worth reporting.
        let silent_for = now.duration_since(entry.last_answered.unwrap_or(entry.first_asked));
        if silent_for > offline_after {
            entry.reported_silent = true;
            tracing::warn!(
                base_url = %source.base_url,
                silent_secs = silent_for.as_secs(),
                never_answered = entry.last_answered.is_none(),
                "mesh peer does not answer; its models are unavailable"
            );
        }
    }
    match refresh {
        // A verified listing is the best account of the endpoint asked so
        // far unless a later-asked one already landed; an unverified answer
        // asked after it still filters it.
        Refresh::Listed(models) => {
            if entry.good_asked_at.is_none_or(|at| at <= asked_at) {
                entry.last_good = Some((now, models));
                entry.good_asked_at = Some(asked_at);
                if entry
                    .listed_unverified
                    .as_ref()
                    .is_some_and(|(at, _)| *at <= asked_at)
                {
                    entry.listed_unverified = None;
                }
            }
        }
        Refresh::Unverified(served) => {
            let newer = entry.good_asked_at.is_none_or(|at| at < asked_at)
                && entry
                    .listed_unverified
                    .as_ref()
                    .is_none_or(|(at, _)| *at <= asked_at);
            if newer {
                entry.listed_unverified = Some((asked_at, served));
            }
            tracing::debug!(
                provider = source.provider.as_str(),
                base_url = %source.base_url,
                "local model discovery left models unverified; keeping the last good listing for the models still listed"
            );
        }
        Refresh::Unreachable => tracing::debug!(
            provider = source.provider.as_str(),
            base_url = %source.base_url,
            "local model discovery failed; serving the catalog without it"
        ),
    }
}

/// Compare serving roots, retaining the scheme, non-default port and proxy prefix.
fn serving_root(base: &str) -> Option<reqwest::Url> {
    let mut url = reqwest::Url::parse(base.trim()).ok()?;
    let path = url.path().trim_end_matches('/');
    let root = path.strip_suffix("/v1").unwrap_or(path).to_owned();
    url.set_path(&root);
    Some(url)
}

struct ModelIdentity<'a> {
    name: String,
    digest: Option<&'a str>,
    context: Option<u32>,
    quant: Option<&'a str>,
}

impl<'a> ModelIdentity<'a> {
    fn new(source: &'a DiscoveredLocalModels, model: &str) -> Self {
        Self {
            name: canonical_ollama_name(model),
            digest: source
                .ollama_tags
                .get(model)
                .map(String::as_str)
                .filter(|d| !d.is_empty()),
            context: source.configured_contexts.get(model).copied(),
            quant: source.served_quants.get(model).map(String::as_str),
        }
    }

    fn matches(&self, other: &Self) -> bool {
        // A configured context is a variant. A runner's live window is metadata.
        if matches!((self.context, other.context), (Some(a), Some(b)) if a != b)
            || matches!((self.quant, other.quant), (Some(a), Some(b)) if !a.eq_ignore_ascii_case(b))
        {
            return false;
        }
        match (self.digest, other.digest) {
            (Some(a), Some(b)) => a == b,
            _ => self.name == other.name,
        }
    }
}

/// Only fold advertised routes. Keep the original listings intact for validation
/// and saved IDs, including tags grouped under a different alias by the provider.
pub(super) fn catalog_twins(
    peers: &[MeshPeer],
    discovered: &[DiscoveredLocalModels],
    routes: &[ocean_providers::ModelRoute],
) -> BTreeMap<String, String> {
    let mut twins = BTreeMap::new();
    let Some(direct) = discovered.iter().find(|s| s.provider == "ollama") else {
        return twins;
    };
    let Some(root) = serving_root(&direct.base_url) else {
        return twins;
    };
    let advertised: HashSet<_> = routes.iter().map(|r| r.id.as_str()).collect();
    let candidates: Vec<_> = direct
        .models
        .iter()
        .filter_map(|model| {
            let id = format!("ollama/{model}");
            advertised
                .contains(id.as_str())
                .then(|| (id, ModelIdentity::new(direct, model)))
        })
        .collect();
    for source in discovered.iter().filter(|s| s.provider == "mesh") {
        if serving_root(&source.base_url).as_ref() != Some(&root) {
            continue;
        }
        let Some(peer) = peers.iter().find(|peer| {
            peer.base_url.trim_end_matches('/') == source.base_url.trim_end_matches('/')
        }) else {
            continue;
        };
        for model in &source.models {
            let id = format!("mesh/{model}@{}", peer.name);
            if !advertised.contains(id.as_str()) {
                continue;
            }
            let identity = ModelIdentity::new(source, model);
            let mut matches = candidates
                .iter()
                .filter(|(_, candidate)| identity.matches(candidate));
            // Don't guess between multiple serving variants of the same weights.
            if let Some((direct_id, _)) = matches.next().filter(|_| matches.next().is_none()) {
                twins.insert(id, direct_id.clone());
            }
        }
    }
    twins
}

pub(super) fn key(source: &LocalModelSource) -> SourceKey {
    (
        source.provider.as_str().to_string(),
        source.base_url.trim().trim_end_matches('/').to_string(),
    )
}

#[derive(serde::Deserialize)]
struct ModelList {
    data: Vec<ListEntry>,
}

#[derive(serde::Deserialize)]
struct ListEntry {
    id: String,
    /// OpenAI-style creation time; Ollama moves it when a model is re-pulled.
    #[serde(default)]
    created: Option<i64>,
    #[serde(flatten)]
    metadata: Value,
}

enum Capabilities {
    /// The backend reported this model's capabilities.
    Known(ShowMetadata),
    /// Ollama's 404 naming the model as not found: missing, if the endpoint
    /// supports capabilities.
    NotFound,
    /// Any other 404: no capability information for this model (a gateway
    /// whose backend for it has no `/api/show`). Listed unverified once the
    /// endpoint is decided.
    NoInformation,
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
            .json::<ModelList>()
            .await
            .ok()
    };
    let Some(listed) = listed.await else {
        return Refresh::Unreachable;
    };
    let mut models: Vec<(String, Option<i64>)> = Vec::new();
    let mut local = BTreeMap::new();
    let mut facts = BTreeMap::new();
    for model in listed.data {
        if ocean_providers::is_local_model_name(&model.id)
            && !models.iter().any(|(id, _)| *id == model.id)
        {
            let listed = ListedModel::read(&model.metadata);
            if let Some(state) = listed_model_state(&model.metadata, &listed, &source.provider) {
                local.insert(model.id.clone(), state);
            }
            if listed != ListedModel::default() {
                facts.insert(model.id.clone(), listed);
            }
            models.push((model.id, model.created));
        }
    }
    let unfiltered = || Listing {
        models: models.iter().map(|(id, _)| id.clone()).collect(),
        local: local.clone(),
        listed: facts.clone(),
        ..Listing::default()
    };

    // Ollama serves its native API beside `/v1`; `/api/show` reports each
    // model's capabilities. llama.cpp has no such endpoint, and neither does
    // an arbitrary compatible gateway, so everything they list is offered.
    if source.provider == ProviderId::LlamaCpp {
        let mut listing = unfiltered();
        let remaining = budget.refresh.saturating_sub(started.elapsed());
        let _ = tokio::time::timeout(
            remaining,
            enrich_llama_cpp(client, base, &mut listing, budget.request),
        )
        .await;
        return Refresh::Listed(listing);
    }
    let Some(root) = base.strip_suffix("/v1") else {
        return Refresh::Listed(unfiltered());
    };
    if models.is_empty() {
        return Refresh::Listed(Listing::default());
    }
    let remaining = budget.refresh.saturating_sub(started.elapsed());
    let tags = tokio::time::timeout(remaining, ollama_tags(client, budget.request, root, bearer))
        .await
        .ok()
        .flatten();
    let tags_answered = tags.is_some();
    let tags = tags.unwrap_or_default();
    let tag_digests: BTreeMap<_, _> = tags
        .iter()
        .filter(|tag| !tag.digest.is_empty())
        .map(|tag| (tag.name.as_str(), tag.digest.as_str()))
        .collect();
    // What the endpoint serves now: each model it lists, and each Ollama tag
    // that shares weights with one (an alias its `/v1/models` may leave out).
    // A model without capability information lends and borrows nothing
    // through its weights, as on a verified refresh.
    let listed_now = |capabilities: &[Option<ShowMetadata>],
                      missing: &HashSet<String>,
                      without_information: &HashSet<String>| {
        let shared: HashSet<&str> = models
            .iter()
            .filter(|(id, _)| !missing.contains(id) && !without_information.contains(id))
            .filter_map(|(id, _)| tag_digests.get(id.as_str()).copied())
            .collect();
        let mut served: BTreeMap<String, ServedModel> = tags
            .iter()
            .filter(|tag| shared.contains(tag.digest.as_str()))
            .filter(|tag| !missing.contains(&tag.name) && !without_information.contains(&tag.name))
            .map(|tag| {
                let alias = ServedModel {
                    digest: Some(tag.digest.clone()),
                    tools: None,
                    quantization: None,
                    context: None,
                    vision: None,
                    size: tag.size,
                    no_information: false,
                };
                (tag.name.clone(), alias)
            })
            .collect();
        for ((id, _), known) in models.iter().zip(capabilities) {
            if missing.contains(id) {
                // An explicit 404 overrides any tool support inferred from
                // sibling tags and contributes no evidence about their weights.
                served.insert(
                    id.clone(),
                    ServedModel {
                        tools: Some(false),
                        ..ServedModel::default()
                    },
                );
                continue;
            }
            let model = ServedModel {
                digest: tag_digests
                    .get(id.as_str())
                    .filter(|_| !without_information.contains(id))
                    .map(|digest| (*digest).to_string()),
                tools: known.as_ref().map(ShowMetadata::calls_tools),
                quantization: known.as_ref().and_then(|known| known.quantization.clone()),
                context: known.as_ref().and_then(|known| known.context),
                vision: known.as_ref().map(ShowMetadata::sees_images),
                size: tags
                    .iter()
                    .find(|tag| tag.name == *id)
                    .and_then(|tag| tag.size),
                no_information: without_information.contains(id),
            };
            served.insert(id.clone(), model);
        }
        Served {
            models: served,
            tags_answered,
        }
    };
    let (provider, endpoint) = key(source);
    let cache_key = |(id, created): &(String, Option<i64>)| {
        (
            provider.clone(),
            endpoint.clone(),
            id.clone(),
            *created,
            tag_digests
                .get(id.as_str())
                .map(|digest| (*digest).to_string()),
        )
    };
    let mut capabilities: Vec<Option<ShowMetadata>> = {
        let mut cached = cache.lock().expect("capability cache poisoned");
        // Forget models this endpoint no longer lists (or lists re-created).
        let current: Vec<CapabilityKey> = models.iter().map(cache_key).collect();
        cached.retain(|stored, _| {
            stored.0 != provider || stored.1 != endpoint || current.contains(stored)
        });
        current.iter().map(|key| cached.get(key).cloned()).collect()
    };
    let remember = |index: usize, known: &ShowMetadata| {
        cache
            .lock()
            .expect("capability cache poisoned")
            .insert(cache_key(&models[index]), known.clone());
    };

    let remaining = budget.refresh.saturating_sub(started.elapsed());
    let mut missing = HashSet::new();
    let mut without_information = HashSet::new();
    let lookups = async {
        // With nothing cached for this endpoint, the lookups decide whether it
        // has a capability endpoint at all. While none has answered, the first
        // `FIRST_PROBES` models are asked at once, and each that fails lets one
        // more be asked, up to `UNDECIDED_PROBES` more, so a gateway listing
        // hundreds of models is asked four, and one whose lookups all fail
        // eight, not swept on every refresh. One answer shows it has one, and every model still
        // unknown is then asked, `SHOW_CONCURRENCY` at a time in a sliding
        // window, so a hung lookup holds only its own slot. Each answer is
        // kept as it lands, so a refresh that runs out of time keeps what was
        // learned. A lookup that fails fast (a reset, a 5xx) is asked once
        // more after the rest, once anything has answered; one that timed out
        // has spent its time, and its backend is busy, so it is not. Only
        // every asked model's latest lookup saying there is no capability
        // endpoint lists the endpoint unfiltered: that listing routes models
        // whose tools are unknown, so a failure beside a not-found answer is
        // no proof, and the endpoint is asked again on the next refresh.
        let mut decided = capabilities.iter().any(Option::is_some);
        let mut allowance = if decided { usize::MAX } else { FIRST_PROBES };
        let mut extra = UNDECIDED_PROBES;
        let mut unasked: std::collections::VecDeque<usize> = (0..models.len())
            .filter(|index| capabilities[*index].is_none())
            .collect();
        let mut retry = std::collections::VecDeque::new();
        let mut retried = vec![false; models.len()];
        let mut asked = vec![false; models.len()];
        let mut no_endpoint = vec![false; models.len()];
        let mut lookups = tokio::task::JoinSet::new();
        loop {
            let window = if decided {
                SHOW_CONCURRENCY
            } else {
                FIRST_PROBES
            };
            while lookups.len() < window {
                let next = if allowance > 0 && !unasked.is_empty() {
                    allowance -= 1;
                    unasked.pop_front()
                } else if decided || no_endpoint.iter().any(|none| *none) {
                    retry.pop_front()
                } else {
                    None
                };
                let Some(index) = next else {
                    break;
                };
                asked[index] = true;
                let client = client.clone();
                let root = root.to_string();
                let bearer = bearer.map(str::to_string);
                let id = models[index].0.clone();
                lookups.spawn(async move {
                    let asked_at = Instant::now();
                    let answer =
                        show_capabilities(&client, budget.request, &root, bearer.as_deref(), &id)
                            .await;
                    (index, answer, asked_at.elapsed() < budget.request)
                });
            }
            let Some(joined) = lookups.join_next().await else {
                break;
            };
            // A dropped task means nothing was learned about this model.
            match joined {
                Ok((index, Capabilities::Known(known), _)) => {
                    remember(index, &known);
                    capabilities[index] = Some(known);
                    no_endpoint[index] = false;
                    decided = true;
                    allowance = usize::MAX;
                }
                Ok((index, Capabilities::NotFound, _)) => {
                    missing.insert(models[index].0.clone());
                    no_endpoint[index] = true;
                }
                Ok((index, Capabilities::NoInformation, _)) => {
                    without_information.insert(models[index].0.clone());
                    no_endpoint[index] = true;
                }
                Ok((index, Capabilities::NoEndpoint, _)) => no_endpoint[index] = true,
                Ok((index, Capabilities::Failed, fast)) => {
                    no_endpoint[index] = false;
                    if !decided && extra > 0 {
                        extra -= 1;
                        allowance += 1;
                    }
                    if fast && !retried[index] {
                        retried[index] = true;
                        retry.push_back(index);
                    }
                }
                Err(_) => {}
            }
        }
        let all_say_none = (0..models.len())
            .filter(|index| asked[*index])
            .all(|index| no_endpoint[index]);
        if !decided && all_say_none {
            return Some(Refresh::Listed(unfiltered()));
        }
        None
    };
    let optional = |path| read_metadata(client, budget.request, root, bearer, path);
    let (lookups, ps, lm_studio) = tokio::join!(
        tokio::time::timeout(remaining, lookups),
        tokio::time::timeout(remaining, optional("api/ps")),
        tokio::time::timeout(remaining, async {
            if source.provider == ProviderId::OpenAiCompatible {
                optional("api/v1/models").await
            } else {
                None
            }
        }),
    );
    let ps = ps.ok().flatten();
    match lookups {
        Ok(Some(Refresh::Listed(mut listing))) => {
            if let Some(info) = lm_studio.ok().flatten() {
                enrich_lm_studio(&mut listing, &info);
            }
            return Refresh::Listed(listing.with_ollama(tags, ps.as_ref()));
        }
        Ok(Some(early)) => return early,
        Ok(None) | Err(_) => {}
    }
    // A listing is only a proof of what the endpoint serves once every model
    // has been asked. A model whose lookup did not complete is unknown, not
    // absent: a partial list stored as a success would be served as a veto
    // against a tool-capable model for as long as it is cached, and would
    // replace the complete listing below. Report it unverified instead, so the
    // last good listing stands and the endpoint is asked again shortly; what
    // was learned is cached, so the next refresh asks only about the rest.
    // A 404 is conclusive only with a successful capability lookup (which
    // may be cached). Keep the 404 verdict scoped to this refresh.
    if !capabilities.iter().any(Option::is_some) {
        missing.clear();
        without_information.clear();
    }
    if lookups.is_err()
        || models.iter().zip(&capabilities).any(|((id, _), known)| {
            known.is_none() && !missing.contains(id) && !without_information.contains(id)
        })
    {
        return Refresh::Unverified(listed_now(&capabilities, &missing, &without_information));
    }
    for (index, known) in capabilities.iter().enumerate() {
        if let Some(known) = known {
            remember(index, known);
        }
    }
    let mut listing = Listing {
        local,
        listed: facts,
        ..Listing::default()
    };
    for ((id, _), known) in models.into_iter().zip(capabilities) {
        let Some(known) = known else {
            // No capability information for it: listed, neither routed nor
            // refused, and asked again on the next refresh.
            if without_information.contains(&id) {
                listing.unverified.push(id);
            }
            continue;
        };
        let calls_tools = known.calls_tools();
        listing.local.entry(id.clone()).or_default().vision = Some(known.sees_images());
        if let Some(quantization) = known.quantization {
            listing.served_quants.insert(id.clone(), quantization);
        }
        if let Some(digest) = tag_digests.get(id.as_str()) {
            listing
                .reported_digests
                .insert(id.clone(), (*digest).to_string());
        }
        if let Some(context) = known.context {
            listing.configured_contexts.insert(id.clone(), context);
            listing.local.entry(id.clone()).or_default().context_window = Some(context);
        }
        if calls_tools {
            listing.models.push(id);
        } else {
            listing.without_tools.push(id);
        }
    }
    // Do not reintroduce a missing model, or route one without capability
    // information, through an Ollama sibling tag.
    let tags = tags
        .into_iter()
        .filter(|tag| !missing.contains(&tag.name) && !without_information.contains(&tag.name))
        .collect();
    Refresh::Listed(listing.with_ollama(tags, ps.as_ref()))
}

#[derive(serde::Deserialize)]
struct OllamaTags {
    models: Vec<OllamaTag>,
}

#[derive(serde::Deserialize)]
struct OllamaTag {
    name: String,
    #[serde(default)]
    digest: String,
    size: Option<u64>,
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
        ocean_providers::is_local_model_name(&tag.name) && seen.insert(tag.name.clone())
    });
    Some(tags)
}

fn listed_model_state(
    info: &Value,
    listed: &ListedModel,
    provider: &ProviderId,
) -> Option<LocalModelState> {
    let loaded = match provider {
        ProviderId::LlamaCpp => {
            info["loaded"]
                .as_bool()
                .or_else(|| match info["status"]["value"].as_str()? {
                    "loaded" => Some(true),
                    "unloaded" | "loading" | "sleeping" => Some(false),
                    _ => None,
                })
        }
        ProviderId::OpenAiCompatible => info["loaded"].as_bool().filter(|loaded| *loaded),
        // Ollama and its mesh peers report runner state through /api/ps.
        _ => None,
    };
    let state = LocalModelState {
        endpoint: None,
        loaded,
        size_bytes: info["size_bytes"]
            .as_u64()
            .or_else(|| info["meta"]["size"].as_u64()),
        context_window: listed.context_window,
        expires_at: (loaded == Some(true))
            .then(|| info["expires_at"].as_str().map(str::to_owned))
            .flatten(),
        vision: listed.images,
        price: listed.price,
    };
    (state != LocalModelState::default()).then_some(state)
}

async fn read_metadata(
    client: &reqwest::Client,
    timeout: Duration,
    root: &str,
    bearer: Option<&str>,
    path: &str,
) -> Option<Value> {
    let mut request = client.get(format!("{root}/{path}")).timeout(timeout);
    if let Some(bearer) = bearer {
        request = request.bearer_auth(bearer);
    }
    metadata(request).await
}

fn enrich_lm_studio(listing: &mut Listing, info: &Value) {
    let Some(models) = info["models"].as_array() else {
        return;
    };
    for id in &listing.models {
        // An instance id identifies the exact runner, even when the same
        // weights are loaded multiple times with different settings.
        let instance = models.iter().find_map(|model| {
            let instances = model["loaded_instances"].as_array()?;
            let instance = instances
                .iter()
                .find(|instance| instance["id"].as_str() == Some(id))?;
            Some((model, instance))
        });
        if let Some((model, instance)) = instance {
            let state = listing.local.entry(id.clone()).or_default();
            state.loaded = Some(true);
            state.size_bytes = model["size_bytes"].as_u64().or(state.size_bytes);
            state.context_window =
                token_count(&instance["config"]["context_length"]).or(state.context_window);
        } else if let Some(model) = models
            .iter()
            .find(|model| model["key"].as_str() == Some(id))
        {
            let state = listing.local.entry(id.clone()).or_default();
            state.size_bytes = model["size_bytes"].as_u64().or(state.size_bytes);
        }
    }
}

async fn enrich_llama_cpp(
    client: &reqwest::Client,
    base: &str,
    listing: &mut Listing,
    timeout: Duration,
) {
    let root = base.strip_suffix("/v1").unwrap_or(base);
    let Ok(url) = reqwest::Url::parse(&format!("{root}/props")) else {
        return;
    };
    for models in listing.models.chunks(SHOW_CONCURRENCY) {
        let mut probes = tokio::task::JoinSet::new();
        for id in models {
            let request = llama_cpp_props(client, url.clone(), id).timeout(timeout);
            let id = id.clone();
            probes.spawn(async move { (id, metadata(request).await) });
        }
        while let Some(result) = probes.join_next().await {
            if let Ok((id, Some(props))) = result {
                let state = listing.local.entry(id).or_default();
                if let Some(sleeping) = props["is_sleeping"].as_bool() {
                    state.loaded = Some(!sleeping);
                }
                state.context_window = llama_cpp_context(&props).or(state.context_window);
                state.vision = Some(llama_cpp_vision(&props));
            }
        }
    }
}

/// Whether an error is Ollama's own not-found for `model`
/// (`model 'foo' not found`, either quote, naming the id it was asked
/// about), so a route-level not-found cannot match a short id.
fn ollama_names_missing(error: &str, model: &str) -> bool {
    ['\'', '"'].into_iter().any(|quote| {
        let open = format!("model {quote}");
        error.match_indices(&open).any(|(start, _)| {
            let rest = &error[start + open.len()..];
            rest.find(quote).is_some_and(|end| {
                rest[end + 1..].starts_with(" not found") && &rest[..end] == model
            })
        })
    })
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
    let Ok(mut response) = request.send().await else {
        return Capabilities::Failed;
    };
    // A rate limit or a timeout says nothing about whether the endpoint has
    // a capability endpoint.
    let status = response.status();
    if status.is_server_error()
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
    {
        return Capabilities::Failed;
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        // Only Ollama's own answer, naming this model as not found, shows the
        // model is missing. Any other 404 (a gateway whose backend for this
        // model has no `/api/show`, a proxy's own not-found, or a rewritten
        // error) says only that there is no capability information for it. A
        // body longer than Ollama's short answer is not that answer (an HTML
        // error page, say), so no more of it is read; a body cut off mid-read
        // is a failed lookup.
        const NOT_FOUND_BODY_LIMIT: usize = 4096;
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => body.extend_from_slice(&chunk),
                Ok(None) => break,
                Err(_) => return Capabilities::Failed,
            }
            if body.len() > NOT_FOUND_BODY_LIMIT {
                return Capabilities::NoInformation;
            }
        }
        let body = serde_json::from_slice::<serde_json::Value>(&body).ok();
        let error = body.as_ref().and_then(|body| body.get("error"));
        let names_missing_model = error
            .and_then(|error| error.as_str().or_else(|| error.get("message")?.as_str()))
            .is_some_and(|error| ollama_names_missing(error, model));
        return if names_missing_model {
            Capabilities::NotFound
        } else {
            Capabilities::NoInformation
        };
    }
    if !status.is_success() {
        return Capabilities::NoEndpoint;
    }
    let Ok(body) = response.json::<serde_json::Value>().await else {
        return Capabilities::NoEndpoint;
    };
    match body.get("capabilities").and_then(|value| value.as_array()) {
        Some(capabilities) => Capabilities::Known(ShowMetadata {
            capabilities: capabilities
                .iter()
                .filter_map(|capability| capability.as_str().map(str::to_string))
                .collect(),
            context: configured_ollama_context(&body),
            quantization: served_ollama_quantization(&body),
        }),
        None => Capabilities::NoEndpoint,
    }
}

#[cfg(test)]
#[path = "../tests/local_model_discovery/refresh.rs"]
mod refresh_tests;

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use axum::{routing::get, routing::post, Json, Router};
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::Arc;

    #[derive(Default)]
    pub(crate) struct GenerateStub {
        pub(crate) requests: Mutex<Vec<(serde_json::Value, Option<String>)>>,
        pub(crate) hold: std::sync::atomic::AtomicBool,
        pub(crate) release: tokio::sync::Notify,
        pub(crate) completed: tokio::sync::Notify,
        pub(crate) response: Mutex<Option<(axum::http::StatusCode, String)>>,
    }

    /// A stub endpoint. `capabilities` maps a model id to what `/api/show`
    /// reports; `None` serves no `/api/show` at all (the llama.cpp shape).
    pub(crate) struct StubEndpoint {
        pub(crate) base_url: String,
        pub(crate) list_requests: Arc<AtomicUsize>,
        pub(crate) show_requests: Arc<AtomicUsize>,
        /// How long `/v1/models` takes to answer, in milliseconds.
        pub(crate) listing_delay_ms: Arc<AtomicU64>,
        pub(crate) running: Arc<Mutex<Option<serde_json::Value>>>,
        pub(crate) generate: Arc<GenerateStub>,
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
        stub_endpoint_on("127.0.0.1:0", models, capabilities, &[], &[], &[], None).await
    }

    /// A stub on `address`; `/api/show` never answers for `unreachable` models.
    pub(crate) async fn stub_endpoint_on(
        address: &str,
        models: &[&str],
        capabilities: Option<&[(&str, &[&str])]>,
        quants: &[(&str, &str)],
        model_info_quants: &[(&str, &str)],
        unreachable: &[&str],
        tags: Option<&[(&str, &str)]>,
    ) -> StubEndpoint {
        let capabilities = capabilities.map(|capabilities| {
            capabilities
                .iter()
                .map(|(model, capabilities)| (*model, *capabilities, None))
                .collect::<Vec<_>>()
        });
        stub_endpoint_with_details_on(
            address,
            models,
            capabilities.as_deref(),
            quants,
            model_info_quants,
            unreachable,
            tags,
        )
        .await
    }

    /// One `/api/show` stub row: model, capabilities, optional extra fields.
    type ShowCapability<'a> = (&'a str, &'a [&'a str], Option<&'a serde_json::Value>);

    /// A stub whose `/api/show` bodies may carry extra per-model fields.
    pub(crate) async fn stub_endpoint_with_details_on(
        address: &str,
        models: &[&str],
        capabilities: Option<&[ShowCapability<'_>]>,
        quants: &[(&str, &str)],
        model_info_quants: &[(&str, &str)],
        unreachable: &[&str],
        tags: Option<&[(&str, &str)]>,
    ) -> StubEndpoint {
        stub_endpoint_with_details_inner(
            address,
            models,
            capabilities,
            quants,
            model_info_quants,
            unreachable,
            tags,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn stub_endpoint_with_details_inner(
        address: &str,
        models: &[&str],
        capabilities: Option<&[ShowCapability<'_>]>,
        quants: &[(&str, &str)],
        model_info_quants: &[(&str, &str)],
        unreachable: &[&str],
        tags: Option<&[(&str, &str)]>,
        relay_listing: bool,
    ) -> StubEndpoint {
        let list_requests = Arc::new(AtomicUsize::new(0));
        let show_requests = Arc::new(AtomicUsize::new(0));
        let listing = json!({
            "object": "list",
            "data": models.iter().map(|id| {
                if relay_listing {
                    json!({"id": id, "object": "model", "max_model_len": 1_048_576})
                } else {
                    json!({"id": id, "object": "model"})
                }
            }).collect::<Vec<_>>(),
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
            let capabilities: HashMap<String, (Vec<String>, Option<serde_json::Value>)> =
                capabilities
                    .iter()
                    .map(|(id, caps, details)| {
                        (
                            (*id).to_string(),
                            (
                                caps.iter().map(|cap| (*cap).to_string()).collect(),
                                details.cloned(),
                            ),
                        )
                    })
                    .collect();
            let quants: HashMap<String, String> = quants
                .iter()
                .map(|(id, quant)| ((*id).to_string(), (*quant).to_string()))
                .collect();
            let model_info_quants: HashMap<String, String> = model_info_quants
                .iter()
                .map(|(id, quant)| ((*id).to_string(), (*quant).to_string()))
                .collect();
            let unreachable: Vec<String> = unreachable.iter().map(|id| (*id).to_string()).collect();
            let counter = show_requests.clone();
            app = app.route(
                "/api/show",
                post(move |Json(body): Json<serde_json::Value>| {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let model = body["model"].as_str().unwrap_or_default().to_string();
                    let found = capabilities.get(&model).cloned();
                    let quant = quants.get(&model).cloned();
                    let model_info_quant = model_info_quants.get(&model).cloned();
                    async move {
                        // A busy model never answers.
                        if unreachable.contains(&model) {
                            std::future::pending::<()>().await;
                        }
                        match found {
                            Some((capabilities, details)) => {
                                let mut info = json!({
                                    "capabilities": capabilities,
                                    "details": {"quantization_level": quant},
                                    "model_info": model_info_quant.map(|quant| json!({
                                        "general.quantization_level": quant
                                    })).unwrap_or_default(),
                                    "parameters": if model.ends_with(":long-context") { "num_ctx 1048576" } else { "" }
                                });
                                if let Some(details) = details.and_then(|value| value.as_object().cloned()) {
                                    for (key, value) in details {
                                        info[key] = value;
                                    }
                                }
                                Ok(Json(info))
                            }
                            None => Err((
                                axum::http::StatusCode::NOT_FOUND,
                                Json(json!({"error": format!("model '{model}' not found")})),
                            )),
                        }
                    }
                }),
            );
        }
        if let Some(tags) = tags {
            let tags = json!({
                "models": tags.iter().map(|(name, digest)| json!({
                    "name": name, "model": name, "digest": digest, "size": 36_000_000_000_u64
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
        let running = Arc::new(Mutex::new(None::<serde_json::Value>));
        let ps = running.clone();
        app = app.route(
            "/api/ps",
            get(move || async move {
                ps.lock()
                    .unwrap()
                    .clone()
                    .map(Json)
                    .ok_or(axum::http::StatusCode::NOT_FOUND)
            }),
        );
        let generate = Arc::new(GenerateStub::default());
        let generation = generate.clone();
        let loaded = running.clone();
        app = app.route(
            "/api/generate",
            post(
                move |headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| {
                    let generation = generation.clone();
                    let loaded = loaded.clone();
                    async move {
                        generation.requests.lock().unwrap().push((
                            body.clone(),
                            headers
                                .get("authorization")
                                .and_then(|value| value.to_str().ok())
                                .map(str::to_string),
                        ));
                        if generation.hold.load(Ordering::SeqCst) {
                            generation.release.notified().await;
                        }
                        let response =
                            generation
                                .response
                                .lock()
                                .unwrap()
                                .clone()
                                .unwrap_or_else(|| {
                                    (
                                        axum::http::StatusCode::OK,
                                        json!({"done": true}).to_string(),
                                    )
                                });
                        if response.0.is_success()
                            && super::super::model_load::completion(&response.1).is_ok()
                        {
                            let mut running = loaded.lock().unwrap();
                            let running = running.get_or_insert_with(|| json!({"models": []}));
                            running["models"]
                                .as_array_mut()
                                .unwrap()
                                .push(json!({"name": body["model"]}));
                        }
                        generation.completed.notify_one();
                        response
                    }
                },
            ),
        );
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
            running,
            generate,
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

        /// A stub serving only `/v1/models`, whose entries carry the given
        /// metadata. `/api/show` never answers, so the listing is the sole
        /// source of what these models report.
        pub(crate) async fn listing_stub(listing: serde_json::Value) -> StubEndpoint {
            let app = Router::new().route("/v1/models", get(move || async move { Json(listing) }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind stub endpoint");
            let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            StubEndpoint {
                base_url,
                list_requests: Arc::new(AtomicUsize::new(0)),
                show_requests: Arc::new(AtomicUsize::new(0)),
                listing_delay_ms: Arc::new(AtomicU64::new(0)),
                running: Arc::new(Mutex::new(None)),
                generate: Arc::new(GenerateStub::default()),
                server,
            }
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

    /// What [`OLLAMA_CAPABILITIES`] says about images. Models without tools are
    /// not listed, but what was learned of them is kept.
    fn sight_of_the_stub_models() -> BTreeMap<String, LocalModelState> {
        OLLAMA_CAPABILITIES
            .map(|(model, capabilities)| {
                let state = LocalModelState {
                    vision: Some(capabilities.contains(&"vision")),
                    ..Default::default()
                };
                (model.to_owned(), state)
            })
            .into()
    }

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

    pub(crate) fn mlx_show_details(model: &str) -> Option<serde_json::Value> {
        match model {
            "qwen4-uncensored:35b-a3b-q4km"
            | "qwen4-uncensored:35b-a3b-oq4e"
            | "qwen4-uncensored:long-context"
            | "hf.co/OpenUncensored/Qwen4-35B-A3B-Uncensored-GGUF:Q4_K_M" => Some(json!({
                "model_info": {
                    "general.architecture": "qwen4moe",
                    "general.quantization_level": "oQ4e-MTP",
                    "qwen4moe.context_length": 1_048_576
                },
                "parameters": "num_ctx 1048576"
            })),
            _ => None,
        }
    }

    pub(crate) async fn studio_endpoint() -> StubEndpoint {
        let mut models = STUDIO_TAGS.map(|(tag, _)| tag).to_vec();
        let mut capabilities: Vec<_> = models
            .iter()
            .map(|&tag| (tag, &["completion", "tools"][..]))
            .collect();
        models.push("embeddinggemma-2:740m");
        capabilities.push(("embeddinggemma-2:740m", &["embedding"]));
        let details = capabilities
            .iter()
            .map(|(model, capabilities)| (*model, *capabilities, mlx_show_details(model)))
            .collect::<Vec<_>>();
        let capabilities = details
            .iter()
            .map(|(model, capabilities, details)| (*model, *capabilities, details.as_ref()))
            .collect::<Vec<_>>();
        stub_endpoint_with_details_on(
            "127.0.0.1:0",
            &models,
            Some(&capabilities),
            &[],
            &[],
            &[],
            Some(&STUDIO_TAGS),
        )
        .await
    }

    pub(crate) async fn relay_endpoint() -> StubEndpoint {
        let models = [
            "qwen4-uncensored:35b-a3b-q4km",
            "qwen4-uncensored:35b-a3b-oq4e",
        ];
        let details = models.map(|model| mlx_show_details(model).unwrap());
        let capabilities = models
            .iter()
            .zip(&details)
            .map(|(model, details)| (*model, &["completion", "tools"][..], Some(details)))
            .collect::<Vec<_>>();
        stub_endpoint_with_details_inner(
            "127.0.0.1:0",
            &models,
            Some(&capabilities),
            &[],
            &[],
            &[],
            None,
            true,
        )
        .await
    }

    #[tokio::test]
    async fn a_relay_without_ollama_endpoints_reports_serving_metadata() {
        let stub = relay_endpoint().await;
        let found = cache(Duration::ZERO)
            .discovered(&[source(ProviderId::Mesh, &stub.base_url)])
            .await;
        let warm = &found[0];
        assert_eq!(warm.models.len(), 2);
        assert!(warm.ollama_tags.is_empty());
        assert!(warm
            .local
            .values()
            .all(|state| state.context_window == Some(1_048_576)));

        let mut env = ocean_providers::ProviderEnv::default();
        env.vars.insert(
            "OCEAN_MESH_PEERS".into(),
            format!("studio={}", stub.base_url),
        );
        let routes = ocean_providers::discovered_model_routes(&env, &found);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].id, "mesh/qwen4-uncensored:35b-a3b-q4km@studio");
        assert_eq!(
            routes[0].label,
            "Qwen4 Uncensored 35B A3B · oQ4e · Studio · 1M ctx"
        );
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
        let qwen4 = routes
            .iter()
            .find(|route| route.id.contains("qwen4-uncensored"))
            .unwrap();
        assert_eq!(
            qwen4.label,
            "Qwen4 Uncensored 35B A3B · oQ4e · Local · 1M ctx"
        );
    }

    #[tokio::test]
    async fn ollama_runner_state_refreshes_independently_of_capabilities() {
        let tags = [
            ("qwen4-uncensored:35b-a3b-q4km", "first"),
            ("qwen4-uncensored:long-context", "second"),
            ("mimo-v2.6:9b-nvfp4", "third"),
        ];
        let models = tags.map(|(id, _)| id);
        let details = models.map(mlx_show_details);
        let capabilities = models
            .iter()
            .zip(&details)
            .map(|(model, details)| (*model, &["tools"][..], details.as_ref()))
            .collect::<Vec<_>>();
        let stub = stub_endpoint_with_details_on(
            "127.0.0.1:0",
            &models,
            Some(&capabilities),
            &[],
            &[],
            &[],
            Some(&tags),
        )
        .await;
        let sources = [source(ProviderId::Mesh, &stub.base_url)];
        let discovery = cache(Duration::ZERO);
        *stub.running.lock().unwrap() = Some(json!({
            "models": [{
                "name": "registry.ollama.ai/library/qwen4-uncensored:35b-a3b-q4km",
                "num_ctx": 32768,
                "size": 123,
                "expires_at": "2026-12-12T12:00:00Z"
            }]
        }));
        let warm = discovery.discovered(&sources).await.remove(0);
        assert_eq!(
            warm.local[models[0]],
            LocalModelState {
                loaded: Some(true),
                size_bytes: Some(36_000_000_000),
                context_window: Some(32768),
                expires_at: Some("2026-12-12T12:00:00Z".into()),
                vision: Some(false),
                ..Default::default()
            }
        );
        assert_eq!(warm.local[models[1]].loaded, Some(false));
        assert_eq!(warm.local[models[1]].context_window, Some(1_048_576));
        assert_eq!(warm.local[models[2]].loaded, Some(false));

        let mut env = ocean_providers::ProviderEnv::default();
        env.vars.insert(
            "OCEAN_MESH_PEERS".into(),
            format!("studio={}", stub.base_url),
        );
        let routes = ocean_providers::discovered_model_routes(&env, std::slice::from_ref(&warm));
        assert_eq!(
            routes[0].label,
            "Qwen4 Uncensored 35B A3B · oQ4e · Studio · 32K ctx"
        );
        assert!(routes[1].label.ends_with(" · 1M ctx"));

        *stub.running.lock().unwrap() = None;
        discovery.discovered(&sources).await;
        discovery.settle().await;
        let found = discovery.usable(&sources[0]).unwrap().0;
        assert_eq!(found.models, warm.models);
        for state in found.local.values() {
            assert_eq!(state.loaded, None);
            assert_eq!(state.expires_at, None);
            assert_eq!(state.size_bytes, Some(36_000_000_000));
        }
        assert_eq!(found.local[models[1]].context_window, Some(1_048_576));
        assert_eq!(stub.show_requests.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn lm_studio_state_uses_instance_ids_and_serving_context() {
        let mut listing = Listing {
            models: ["gemma", "gemma:large", "gemma:small", "cold"]
                .map(str::to_owned)
                .to_vec(),
            ..Listing::default()
        };
        enrich_lm_studio(
            &mut listing,
            &json!({"models": [
                {"key": "gemma", "size_bytes": 123, "max_context_length": 262144, "loaded_instances": [
                    {"id": "gemma:large", "config": {"context_length": 32768}},
                    {"id": "gemma:small", "config": {"context_length": 8192}}
                ]},
                {"key": "cold", "size_bytes": 456, "loaded_instances": []}
            ]}),
        );
        assert_eq!(listing.local["gemma:large"].context_window, Some(32768));
        assert_eq!(listing.local["gemma:small"].context_window, Some(8192));
        assert_eq!(listing.local["gemma:small"].loaded, Some(true));
        assert_eq!(listing.local["gemma"].context_window, None);
        assert_eq!(listing.local["gemma"].size_bytes, Some(123));
        assert_eq!(listing.local["cold"].loaded, None);
    }

    #[tokio::test]
    async fn listings_say_which_models_take_images() {
        let shown: &[(&str, &[&str])] = &[("sees", &["tools", "vision"]), ("reads", &["tools"])];
        let stub = stub_endpoint(&["sees", "reads"], Some(shown)).await;
        for provider in [ProviderId::Ollama, ProviderId::Mesh] {
            let sources = [source(provider, &stub.base_url)];
            let found = cache(Duration::from_secs(60)).discovered(&sources).await;
            assert_eq!(found[0].local["sees"].vision, Some(true));
            assert_eq!(found[0].local["reads"].vision, Some(false));
        }

        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data": [{"id": "m"}]})) }),
            )
            .route(
                "/props",
                get(|| async { Json(json!({"modalities": {"vision": true}})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let sources = [source(ProviderId::LlamaCpp, &base)];
        let found = cache(Duration::from_secs(60)).discovered(&sources).await;
        assert_eq!(found[0].local["m"].vision, Some(true));
        server.abort();
    }

    /// An endpoint that only serves `/v1/models` still says there what its models
    /// can do.
    #[tokio::test]
    async fn a_listed_model_is_what_its_entry_says() {
        let stub = StubEndpoint::listing_stub(json!({
            "object": "list",
            "data": [
                {"id": "seatC", "object": "model", "max_model_len": 131072},
                {"id": "other", "object": "model", "context_length": 8192},
                {"id": "bare", "object": "model"},
                {"id": "vendor/sees", "architecture": {"input_modalities": ["text", "image"]},
                    "reasoning": {"mandatory": true, "supported_efforts": ["high", "low"]},
                    "pricing": {"prompt": "0.0000005", "completion": "0.000002"}}
            ]
        }))
        .await;
        let compatible = [source(ProviderId::OpenAiCompatible, &stub.base_url)];
        let found = cache(Duration::from_secs(60)).discovered(&compatible).await;
        assert_eq!(found[0].models, ["seatC", "other", "bare", "vendor/sees"]);
        assert_eq!(found[0].local["seatC"].context_window, Some(131_072));
        assert_eq!(found[0].local["other"].context_window, Some(8_192));
        // A model with no context metadata reports nothing rather than a guess.
        assert!(!found[0].local.contains_key("bare"));
        let sees = &found[0].local["vendor/sees"];
        assert_eq!(sees.vision, Some(true));
        let price = sees.price.map(|price| (price.input, price.output));
        assert_eq!(price, Some((0.5, 2.0)));

        let mut env = ocean_providers::ProviderEnv::default();
        env.vars
            .insert("OCEAN_OPENAI_BASE_URL".into(), stub.base_url.clone());
        let routes = ocean_providers::discovered_model_routes(&env, &found);
        for (model, levels) in [("bare", &[][..]), ("vendor/sees", &["low", "high"])] {
            let route = routes.iter().find(|route| route.model_id == model);
            assert_eq!(route.expect(model).effort_levels, levels, "{model}");
        }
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
    async fn served_quants_flow_from_api_show_to_picker_labels() {
        let stub = stub_endpoint_on(
            "127.0.0.1:0",
            &["weights:latest"],
            Some(&[("weights:latest", &["tools"])]),
            &[("weights:latest", "Q5_K_M")],
            &[],
            &[],
            Some(&[("weights:latest", "digest")]),
        )
        .await;
        let found = cache(Duration::ZERO)
            .discovered(&[source(ProviderId::Mesh, &stub.base_url)])
            .await;
        assert_eq!(found[0].served_quants["weights:latest"], "Q5_K_M");

        let mut env = ocean_providers::ProviderEnv::default();
        env.vars.insert(
            "OCEAN_MESH_PEERS".into(),
            format!("studio={}", stub.base_url),
        );
        let routes = ocean_providers::discovered_model_routes(&env, &found);
        assert_eq!(routes[0].label, "Weights · Q5_K_M · Studio");
    }

    #[tokio::test]
    async fn a_flat_model_info_quantization_key_names_the_served_quant() {
        let stub = stub_endpoint_on(
            "127.0.0.1:0",
            &["weights:latest"],
            Some(&[("weights:latest", &["tools"])]),
            &[],
            &[("weights:latest", "IQ4_XS")],
            &[],
            Some(&[("weights:latest", "digest")]),
        )
        .await;
        let found = cache(Duration::ZERO)
            .discovered(&[source(ProviderId::Mesh, &stub.base_url)])
            .await;
        assert_eq!(found[0].served_quants["weights:latest"], "IQ4_XS");
    }

    #[tokio::test]
    async fn show_metadata_is_kept_for_non_tool_models_added_by_digest() {
        let models = ["weights:tools", "weights:long-context"];
        let stub = stub_endpoint_on(
            "127.0.0.1:0",
            &models,
            Some(&[(models[0], &["tools"]), (models[1], &["completion"])]),
            &[(models[0], "Q4-K-M"), (models[1], "Q5-K-M")],
            &[],
            &[],
            Some(&[(models[0], "digest"), (models[1], "digest")]),
        )
        .await;

        let found = cache(Duration::ZERO)
            .discovered(&[source(ProviderId::Ollama, &stub.base_url)])
            .await;

        assert_eq!(found[0].models, models);
        assert_eq!(found[0].served_quants[models[1]], "Q5_K_M");
        assert_eq!(found[0].configured_contexts[models[1]], 1_048_576);
    }

    #[tokio::test]
    async fn a_changed_weights_digest_invalidates_cached_capabilities() {
        let generation = Arc::new(AtomicUsize::new(0));
        let show_requests = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data": [{"id": "alias", "created": 1}]})) }),
            )
            .route("/api/tags", get({
                let generation = generation.clone();
                move || {
                    let digest = format!("digest-{}", generation.load(Ordering::SeqCst));
                    async move { Json(json!({"models": [{"name": "alias", "digest": digest}]})) }
                }
            }))
            .route("/api/show", post({
                let show_requests = show_requests.clone();
                move || {
                    show_requests.fetch_add(1, Ordering::SeqCst);
                    async { Json(json!({"capabilities": ["tools"]})) }
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let source = source(ProviderId::Ollama, &base_url);
        let capabilities = CapabilityCache::default();

        for expected in 1..=2 {
            let refresh =
                fetch_tool_capable_models(&reqwest::Client::new(), &source, &capabilities, INLINE)
                    .await;
            assert!(matches!(refresh, Refresh::Listed(_)));
            assert_eq!(show_requests.load(Ordering::SeqCst), expected);
            generation.fetch_add(1, Ordering::SeqCst);
        }
        server.abort();
    }

    /// A first probe that fails fast (a reset connection) is asked again
    /// after the rest, so one transient error does not leave the refresh
    /// unverified.
    #[tokio::test]
    async fn a_first_probe_that_fails_fast_is_asked_again() {
        for has_show in [true, false] {
            first_probe_fails_fast(has_show).await;
        }
    }

    /// A gateway that shows one backend's models but has no `/api/show` for
    /// another's (the Studio's fast route: a plain 404 for its MLX models,
    /// which serve and call tools) lists those unverified, neither routed
    /// nor refused, even when a tag shares a routed model's weights, and the
    /// listing still verifies; only a model Ollama names as not found is
    /// refused, not one behind a proxy's own not-found.
    #[tokio::test]
    async fn only_ollamas_not_found_refuses_a_model() {
        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async {
                    Json(json!({"data": [
                        {"id": "mlx-model"}, {"id": "shown"}, {"id": "gone"}, {"id": "proxied"},
                        {"id": "wrapped"}, {"id": "show"}
                    ]}))
                }),
            )
            .route(
                "/api/tags",
                get(|| async {
                    Json(json!({"models": [
                        {"name": "shown", "digest": "same-weights"},
                        {"name": "mlx-model", "digest": "same-weights"}
                    ]}))
                }),
            )
            .route(
                "/api/show",
                post(|Json(body): Json<serde_json::Value>| async move {
                    match body["model"].as_str() {
                        Some("shown") => (
                            axum::http::StatusCode::OK,
                            Json(json!({"capabilities": ["completion", "tools"]})),
                        ),
                        Some("gone") => (
                            axum::http::StatusCode::NOT_FOUND,
                            Json(json!({"error": "model 'gone' not found"})),
                        ),
                        Some("proxied") => (
                            axum::http::StatusCode::NOT_FOUND,
                            Json(json!({"error": "Not Found"})),
                        ),
                        Some("wrapped") => (
                            axum::http::StatusCode::NOT_FOUND,
                            Json(json!({"error": {"message": "model 'wrapped' not found"}})),
                        ),
                        Some("show") => (
                            axum::http::StatusCode::NOT_FOUND,
                            Json(json!({"error": "path /api/show not found"})),
                        ),
                        _ => (
                            axum::http::StatusCode::NOT_FOUND,
                            Json(json!({"detail": "Not Found"})),
                        ),
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        for provider in [ProviderId::Mesh, ProviderId::OpenAiCompatible] {
            let sources = [source(provider.clone(), &base_url)];
            let discovery = cache(Duration::from_secs(60));
            let found = discovery.discovered(&sources).await;
            assert_eq!(found[0].models, ["shown"], "{provider:?}");
            assert_eq!(
                found[0].unverified,
                ["mlx-model", "proxied", "show"],
                "{provider:?}: neither routed nor refused, even beside a sibling tag"
            );
            assert!(
                discovery.usable(&sources[0]).is_some(),
                "{provider:?}: the listing verified"
            );
        }
        server.abort();

        // Only a 404 means no information: a refused lookup leaves the
        // refresh unverified.
        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data": [{"id": "shown"}, {"id": "locked"}]})) }),
            )
            .route(
                "/api/show",
                post(|Json(body): Json<serde_json::Value>| async move {
                    match body["model"].as_str() {
                        Some("shown") => (
                            axum::http::StatusCode::OK,
                            Json(json!({"capabilities": ["completion", "tools"]})),
                        ),
                        Some("big") => (
                            axum::http::StatusCode::NOT_FOUND,
                            Json(json!({
                                "error": "model 'big' not found",
                                "trace": "x".repeat(8192)
                            })),
                        ),
                        _ => (axum::http::StatusCode::FORBIDDEN, Json(json!({}))),
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        assert!(matches!(
            fetch_tool_capable_models(
                &reqwest::Client::new(),
                &source(ProviderId::OpenAiCompatible, &base_url),
                &CapabilityCache::default(),
                INLINE,
            )
            .await,
            Refresh::Unverified(_)
        ));
        // A 404 longer than Ollama's short answer is not that answer, and is
        // not read to the end; it still counts toward an endpoint without a
        // capability endpoint.
        assert!(matches!(
            show_capabilities(
                &reqwest::Client::new(),
                Duration::from_secs(5),
                base_url.trim_end_matches("/v1"),
                None,
                "big",
            )
            .await,
            Capabilities::NoInformation
        ));
        server.abort();

        // A hosted gateway whose every `/api/show` is a long HTML 404 page
        // has no capability endpoint: it lists everything it serves.
        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data": [{"id": "hosted-a"}, {"id": "hosted-b"}]})) }),
            )
            .route(
                "/api/show",
                post(|| async {
                    (
                        axum::http::StatusCode::NOT_FOUND,
                        format!("<html>{}</html>", "x".repeat(8192)),
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let Refresh::Listed(listing) = fetch_tool_capable_models(
            &reqwest::Client::new(),
            &source(ProviderId::OpenAiCompatible, &base_url),
            &CapabilityCache::default(),
            INLINE,
        )
        .await
        else {
            panic!("an endpoint without capability information still verifies");
        };
        assert_eq!(listing.models, ["hosted-a", "hosted-b"]);
        server.abort();

        // On an unverified refresh too, a model without capability
        // information borrows no verdict from a sibling on its weights.
        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async {
                    Json(json!({"data": [
                        {"id": "shown"}, {"id": "plain"}, {"id": "mlx-model"}, {"id": "broken"}
                    ]}))
                }),
            )
            .route(
                "/api/tags",
                get(|| async {
                    Json(json!({"models": [
                        {"name": "plain", "digest": "plain-weights"},
                        {"name": "mlx-model", "digest": "plain-weights"}
                    ]}))
                }),
            )
            .route(
                "/api/show",
                post(|Json(body): Json<serde_json::Value>| async move {
                    match body["model"].as_str() {
                        Some("shown") => (
                            axum::http::StatusCode::OK,
                            Json(json!({"capabilities": ["completion", "tools"]})),
                        ),
                        Some("plain") => (
                            axum::http::StatusCode::OK,
                            Json(json!({"capabilities": ["completion"]})),
                        ),
                        Some("broken") => (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({})),
                        ),
                        _ => (
                            axum::http::StatusCode::NOT_FOUND,
                            Json(json!({"detail": "Not Found"})),
                        ),
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let Refresh::Unverified(served) = fetch_tool_capable_models(
            &reqwest::Client::new(),
            &source(ProviderId::Mesh, &base_url),
            &CapabilityCache::default(),
            INLINE,
        )
        .await
        else {
            panic!("the failed lookup leaves the refresh unverified");
        };
        let tools = served.tools();
        assert_eq!(tools["plain"], Some(false));
        assert_eq!(tools["mlx-model"], None, "not refused through its weights");
        assert_eq!(tools["shown"], Some(true));
        server.abort();

        // A later answer that the model has no tools takes it out of the
        // unverified ones.
        let mut listing = Listing {
            models: vec!["shown".into()],
            unverified: vec!["mlx-model".into()],
            ..Listing::default()
        };
        let model = |tools| ServedModel {
            digest: None,
            tools,
            quantization: None,
            context: None,
            vision: None,
            size: None,
            no_information: false,
        };
        listing.retain_served(&Served {
            models: BTreeMap::from([
                ("shown".to_string(), model(Some(true))),
                ("mlx-model".to_string(), model(Some(false))),
            ]),
            tags_answered: true,
        });
        assert_eq!(listing.models, ["shown"]);
        assert!(listing.unverified.is_empty(), "refused, not unverified");

        // An unverified answer that a routed model now has no capability
        // information lists it unverified, as a verified one would.
        let mut listing = Listing {
            models: vec!["shown".into(), "mlx-model".into()],
            ..Listing::default()
        };
        listing.retain_served(&Served {
            models: BTreeMap::from([
                ("shown".to_string(), model(None)),
                (
                    "mlx-model".to_string(),
                    ServedModel {
                        no_information: true,
                        ..model(None)
                    },
                ),
            ]),
            tags_answered: true,
        });
        assert_eq!(listing.models, ["shown"], "a failed lookup keeps its route");
        assert_eq!(listing.unverified, ["mlx-model"]);

        // Nor does an older refusal stand, or its old tag on routed weights
        // route it while `/api/tags` is silent.
        let mut listing = Listing {
            models: vec!["shown".into(), "mlx-model".into()],
            ollama_tags: BTreeMap::from([
                ("shown".to_string(), "same-weights".to_string()),
                ("mlx-model".to_string(), "same-weights".to_string()),
            ]),
            without_tools: vec!["mlx-model".into()],
            ..Listing::default()
        };
        listing.retain_served(&Served {
            models: BTreeMap::from([
                ("shown".to_string(), model(None)),
                (
                    "mlx-model".to_string(),
                    ServedModel {
                        no_information: true,
                        ..model(None)
                    },
                ),
            ]),
            tags_answered: false,
        });
        assert_eq!(listing.models, ["shown"]);
        assert!(!listing.ollama_tags.contains_key("mlx-model"));
        assert!(listing.without_tools.is_empty(), "not refused");
        assert_eq!(listing.unverified, ["mlx-model"]);

        // Ollama's not-found, in either quote, for the id it was asked about;
        // not a route's own, and not another tag's.
        assert!(ollama_names_missing("model 'foo' not found", "foo"));
        assert!(ollama_names_missing(
            "model \"foo\" not found, try pulling it first",
            "foo"
        ));
        assert!(!ollama_names_missing("model 'foo' not found", "foo:latest"));
        assert!(!ollama_names_missing("model 'bar' not found", "foo"));
        assert!(!ollama_names_missing("path /api/show not found", "show"));
        assert!(!ollama_names_missing("model 'foo:7b' not found", "foo"));
    }

    #[tokio::test]
    async fn a_model_missing_from_api_show_is_excluded_and_checked_again() {
        let stub = stub_endpoint_on(
            "127.0.0.1:0",
            &["missing", "tool-model"],
            Some(&[("tool-model", &["tools"])]),
            &[],
            &[],
            &[],
            Some(&[("tool-model", "shared"), ("missing", "shared")]),
        )
        .await;
        let client = reqwest::Client::new();
        for provider in [ProviderId::OpenAiCompatible, ProviderId::Mesh] {
            let source = source(provider, &stub.base_url);
            let capabilities = CapabilityCache::default();
            let before = stub.show_requests.load(Ordering::SeqCst);
            for expected in [2, 3] {
                let Refresh::Listed(listing) =
                    fetch_tool_capable_models(&client, &source, &capabilities, INLINE).await
                else {
                    panic!("the tool-capable model should allow a verified listing");
                };
                assert_eq!(listing.models, ["tool-model"]);
                assert!(!listing.ollama_tags.contains_key("missing"));
                assert_eq!(stub.show_requests.load(Ordering::SeqCst), before + expected);
            }
        }
        stub.stop();
    }

    /// An endpoint whose every lookup fails (a 502, or a rate limit) is asked
    /// about the first probes and `UNDECIDED_PROBES` more, not every model,
    /// and is not taken to lack a capability endpoint; one without
    /// `/api/show` (a 404 for every model) is asked only the first probes,
    /// and listed unfiltered.
    #[tokio::test]
    async fn an_endpoint_whose_lookups_all_fail_is_not_swept() {
        for status in [
            axum::http::StatusCode::BAD_GATEWAY,
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            axum::http::StatusCode::REQUEST_TIMEOUT,
            axum::http::StatusCode::NOT_FOUND,
        ] {
            lookups_all_fail(status).await;
        }
    }

    async fn lookups_all_fail(status: axum::http::StatusCode) {
        let asked = Arc::new(AtomicUsize::new(0));
        let listing: Vec<_> = (0..40).map(|n| json!({"id": format!("m{n}")})).collect();
        let app = Router::new()
            .route(
                "/v1/models",
                get(move || async move { Json(json!({"data": listing})) }),
            )
            .route(
                "/api/show",
                post({
                    let asked = asked.clone();
                    move || {
                        asked.fetch_add(1, Ordering::SeqCst);
                        async move { status }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let source = source(ProviderId::Mesh, &base_url);

        let refresh = fetch_tool_capable_models(
            &reqwest::Client::new(),
            &source,
            &CapabilityCache::default(),
            INLINE,
        )
        .await;
        if status == axum::http::StatusCode::NOT_FOUND {
            let Refresh::Listed(listing) = refresh else {
                panic!("no capability endpoint: listed unfiltered");
            };
            assert_eq!(listing.models.len(), 40);
            assert_eq!(asked.load(Ordering::SeqCst), FIRST_PROBES);
        } else {
            assert!(matches!(refresh, Refresh::Unverified(_)), "{status}");
            assert_eq!(
                asked.load(Ordering::SeqCst),
                FIRST_PROBES + UNDECIDED_PROBES,
                "{status}"
            );
        }
        server.abort();
    }

    /// When the first probes fail and a later model answers, every model is
    /// asked in the same refresh, the failed probes again last.
    #[tokio::test]
    async fn one_answer_after_failed_probes_has_every_model_asked() {
        let failed_once = Arc::new(Mutex::new(HashSet::new()));
        let listing: Vec<_> = (0..30).map(|n| json!({"id": format!("m{n:02}")})).collect();
        let app = Router::new()
            .route(
                "/v1/models",
                get(move || async move { Json(json!({"data": listing})) }),
            )
            .route(
                "/api/show",
                post({
                    let failed_once = failed_once.clone();
                    move |Json(body): Json<serde_json::Value>| {
                        let model = body["model"].as_str().unwrap_or_default().to_string();
                        let first_four = ["m00", "m01", "m02", "m03"].contains(&model.as_str());
                        let fail = first_four && failed_once.lock().unwrap().insert(model);
                        async move {
                            if fail {
                                Err(axum::http::StatusCode::BAD_GATEWAY)
                            } else {
                                Ok(Json(json!({"capabilities": ["tools"]})))
                            }
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let source = source(ProviderId::Ollama, &base_url);

        let refresh = fetch_tool_capable_models(
            &reqwest::Client::new(),
            &source,
            &CapabilityCache::default(),
            INLINE,
        )
        .await;
        let Refresh::Listed(listing) = refresh else {
            panic!("every model is asked once one answers");
        };
        assert_eq!(listing.models.len(), 30);
        server.abort();
    }

    /// A refresh that runs out of time while one first probe hangs keeps
    /// what the others answered.
    #[tokio::test]
    async fn a_hung_first_probe_loses_no_other_answer() {
        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data": [{"id": "hung"}, {"id": "a"}, {"id": "b"}]})) }),
            )
            .route(
                "/api/show",
                post(|Json(body): Json<serde_json::Value>| async move {
                    if body["model"] == "hung" {
                        std::future::pending::<()>().await;
                    }
                    Json(json!({"capabilities": ["tools"]}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let source = source(ProviderId::Mesh, &base_url);
        let budget = Budget {
            request: Duration::from_secs(5),
            refresh: Duration::from_millis(500),
        };

        let refresh = fetch_tool_capable_models(
            &reqwest::Client::new(),
            &source,
            &CapabilityCache::default(),
            budget,
        )
        .await;
        let Refresh::Unverified(served) = refresh else {
            panic!("the hung lookup leaves the refresh unverified");
        };
        let tools: Vec<_> = served
            .tools()
            .into_iter()
            .map(|(id, tools)| (id.to_string(), tools))
            .collect();
        assert_eq!(
            tools,
            [
                ("a".to_string(), Some(true)),
                ("b".to_string(), Some(true)),
                ("hung".to_string(), None)
            ]
        );
        server.abort();
    }

    /// A hung lookup holds only its own slot, and a lookup that fails fast
    /// once anywhere in the sweep is asked again, within the same refresh.
    #[tokio::test]
    async fn a_hung_lookup_holds_only_its_own_slot() {
        let failed_once = Arc::new(AtomicUsize::new(0));
        let listing: Vec<_> = (0..12).map(|n| json!({"id": format!("m{n:02}")})).collect();
        let app = Router::new()
            .route(
                "/v1/models",
                get(move || async move { Json(json!({"data": listing})) }),
            )
            .route(
                "/api/show",
                post({
                    let failed_once = failed_once.clone();
                    move |Json(body): Json<serde_json::Value>| {
                        let model = body["model"].as_str().unwrap_or_default().to_string();
                        let fail =
                            model == "m05" && failed_once.fetch_add(1, Ordering::SeqCst) == 0;
                        async move {
                            if model == "m01" {
                                std::future::pending::<()>().await;
                            }
                            if fail {
                                Err(axum::http::StatusCode::BAD_GATEWAY)
                            } else {
                                Ok(Json(json!({"capabilities": ["tools"]})))
                            }
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let source = source(ProviderId::Mesh, &base_url);
        let budget = Budget {
            request: Duration::from_secs(5),
            refresh: Duration::from_secs(1),
        };

        let refresh = fetch_tool_capable_models(
            &reqwest::Client::new(),
            &source,
            &CapabilityCache::default(),
            budget,
        )
        .await;
        let Refresh::Unverified(served) = refresh else {
            panic!("the hung lookup leaves the refresh unverified");
        };
        let unknown: Vec<_> = served
            .tools()
            .into_iter()
            .filter(|(_, tools)| *tools != Some(true))
            .map(|(id, _)| id.to_string())
            .collect();
        assert_eq!(
            unknown,
            ["m01"],
            "every other model, m05 on its retry, answered"
        );
        assert_eq!(failed_once.load(Ordering::SeqCst), 2, "m05 was asked twice");
        server.abort();
    }

    async fn first_probe_fails_fast(has_show: bool) {
        let flaky_asked = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data": [{"id": "flaky"}, {"id": "steady"}]})) }),
            )
            .route(
                "/api/show",
                post({
                    let flaky_asked = flaky_asked.clone();
                    move |Json(body): Json<serde_json::Value>| {
                        let first = body["model"] == "flaky"
                            && flaky_asked.fetch_add(1, Ordering::SeqCst) == 0;
                        async move {
                            if first {
                                Err(axum::http::StatusCode::BAD_GATEWAY)
                            } else if has_show {
                                Ok(Json(json!({"capabilities": ["tools"]})))
                            } else {
                                Err(axum::http::StatusCode::NOT_FOUND)
                            }
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let source = source(ProviderId::Ollama, &base_url);

        let refresh = fetch_tool_capable_models(
            &reqwest::Client::new(),
            &source,
            &CapabilityCache::default(),
            INLINE,
        )
        .await;
        let Refresh::Listed(listing) = refresh else {
            panic!("a retried probe completes the listing (has /api/show: {has_show})");
        };
        assert_eq!(listing.models, ["flaky", "steady"]);
        assert_eq!(flaky_asked.load(Ordering::SeqCst), 2);
        server.abort();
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
                served_quants: BTreeMap::new(),
                local: sight_of_the_stub_models(),
                listed: BTreeMap::new(),
                configured_contexts: BTreeMap::new(),
                unverified: Vec::new(),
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
                served_quants: BTreeMap::new(),
                local: sight_of_the_stub_models(),
                listed: BTreeMap::new(),
                configured_contexts: BTreeMap::new(),
                unverified: Vec::new(),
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
    async fn each_configured_peer_reports_how_it_stands() {
        let stub = stub_endpoint(&OLLAMA_MODELS, Some(&OLLAMA_CAPABILITIES)).await;
        let peers = [
            MeshPeer {
                name: "studio".into(),
                base_url: format!("{}/", stub.base_url),
            },
            MeshPeer {
                name: "lab".into(),
                base_url: "http://127.0.0.1:9/v1".into(),
            },
        ];
        let discovery = cache(Duration::ZERO).with_offline_after(Duration::from_millis(200));
        let never_asked = discovery.peer_health(&peers);
        assert!(never_asked
            .iter()
            .all(|peer| !peer.up && peer.models == 0 && peer.since_answer.is_none()));

        discovery
            .discovered(&[source(ProviderId::Mesh, &stub.base_url)])
            .await;
        let health = discovery.peer_health(&peers);
        assert_eq!(health[0].name, "studio");
        assert!(health[0].up, "the trailing slash names the same peer");
        assert_eq!(health[0].models, 2);
        assert!(health[0].since_answer.is_some());
        assert_eq!(
            health[1],
            MeshPeerHealth {
                name: "lab".into(),
                up: false,
                models: 0,
                since_answer: None,
            },
            "a configured peer never reached is reported down"
        );

        stub.stop();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let down = &discovery.peer_health(&peers)[0];
        assert!(!down.up, "silent past the offline window");
        assert_eq!(down.models, 2, "its last listing is still counted");
        assert!(down
            .since_answer
            .is_some_and(|since| since >= Duration::from_millis(300)));
    }

    #[tokio::test]
    async fn a_peer_counts_its_models_as_the_picker_shows_them() {
        let studio = studio_endpoint().await;
        let peers = [MeshPeer {
            name: "studio".into(),
            base_url: studio.base_url.clone(),
        }];
        let discovery = cache(Duration::ZERO);
        let listed = discovery
            .discovered(&[source(ProviderId::Mesh, &studio.base_url)])
            .await;
        assert_eq!(
            listed[0].models.len(),
            STUDIO_TAGS.len(),
            "every tag is listed"
        );
        let distinct: HashSet<_> = STUDIO_TAGS.iter().map(|(_, digest)| digest).collect();
        assert_eq!(
            discovery.peer_health(&peers)[0].models,
            distinct.len(),
            "tags serving the same weights count once"
        );
    }

    #[test]
    fn a_model_on_new_weights_takes_what_this_refresh_learned() {
        let ids = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(id, value)| ((*id).to_string(), (*value).to_string()))
                .collect()
        };
        let old = || Listing {
            models: vec!["qwen".into(), "qwen:latest".into()],
            ollama_tags: ids(&[("qwen", "old"), ("qwen:latest", "old")]),
            served_quants: ids(&[("qwen", "Q4_K_M"), ("qwen:latest", "Q4_K_M")]),
            reported_digests: ids(&[("qwen", "old"), ("qwen:latest", "old")]),
            local: BTreeMap::from([(
                "qwen".to_string(),
                LocalModelState {
                    loaded: Some(true),
                    size_bytes: Some(1),
                    context_window: Some(8192),
                    expires_at: Some("soon".into()),
                    ..Default::default()
                },
            )]),
            configured_contexts: BTreeMap::from([("qwen".to_string(), 8192)]),
            ..Listing::default()
        };
        let model = |digest: Option<&str>, tools, quantization: Option<&str>, size| ServedModel {
            digest: digest.map(str::to_string),
            tools,
            quantization: quantization.map(str::to_string),
            context: quantization.map(|_| 32768),
            vision: quantization.map(|_| true),
            size,
            no_information: false,
        };

        // Re-pulled, with `/api/tags` answering: the model takes its own new
        // facts, and its alias on the same weights shares its quantization.
        let mut listing = old();
        listing.retain_served(&Served {
            models: BTreeMap::from([
                (
                    "qwen".to_string(),
                    model(Some("new"), Some(true), Some("Q8_0"), Some(2)),
                ),
                (
                    "qwen:latest".to_string(),
                    model(Some("new"), None, None, Some(2)),
                ),
            ]),
            tags_answered: true,
        });
        assert_eq!(listing.models, ["qwen", "qwen:latest"]);
        assert_eq!(listing.served_quants["qwen"], "Q8_0");
        assert_eq!(
            listing.served_quants["qwen:latest"], "Q8_0",
            "the alias shares it"
        );
        assert_eq!(listing.configured_contexts["qwen"], 32768);
        let state = &listing.local["qwen"];
        assert_eq!(state.size_bytes, Some(2), "the new weights' size");
        assert_eq!(state.context_window, Some(32768));
        assert_eq!(state.vision, Some(true));
        assert_eq!(state.loaded, None, "the old weights' runner says nothing");
        assert_eq!(state.expires_at, None);
        assert_eq!(listing.ollama_tags["qwen:latest"], "new");

        // `/api/tags` silent: no digest to compare, but the model's own lookup
        // still replaces what was known.
        let mut listing = old();
        listing.retain_served(&Served {
            models: BTreeMap::from([(
                "qwen".to_string(),
                model(None, Some(true), Some("Q8_0"), None),
            )]),
            tags_answered: false,
        });
        assert_eq!(listing.served_quants["qwen"], "Q8_0");
        assert_eq!(listing.configured_contexts["qwen"], 32768);
        assert_eq!(
            listing.local["qwen"].size_bytes,
            Some(1),
            "kept: nothing newer"
        );
        assert!(
            listing.models.iter().any(|id| id == "qwen:latest"),
            "its alias stays"
        );
    }

    /// A daemon holding a verified listing routes a model added since, once
    /// its own lookup proves tools, while another model's lookup still fails.
    #[test]
    fn a_model_added_since_the_verified_listing_routes_once_proven() {
        let entries = Mutex::new(HashMap::new());
        let peer = source(ProviderId::Mesh, "http://127.0.0.1:9/v1");
        let offline_after = Duration::from_secs(60);
        let start = Instant::now();
        let listed = Listing {
            models: vec!["qwen".into()],
            without_tools: vec!["rerank".into()],
            reported_digests: BTreeMap::from([("rerank".to_string(), "old-weights".to_string())]),
            ..Listing::default()
        };
        store(
            &entries,
            &peer,
            Refresh::Listed(listed),
            start,
            offline_after,
        );
        let model = |tools| ServedModel {
            digest: None,
            tools,
            quantization: None,
            context: Some(8192),
            vision: None,
            size: None,
            no_information: false,
        };
        let served = Served {
            models: BTreeMap::from([
                ("qwen".to_string(), model(Some(true))),
                ("glm".to_string(), model(Some(true))),
                ("mimo".to_string(), model(None)),
                ("embed".to_string(), model(Some(false))),
                // Its lookup did not complete this time; the verified
                // listing found it without tools.
                ("rerank".to_string(), model(None)),
            ]),
            tags_answered: true,
        };
        let later = start + Duration::from_millis(10);
        store(
            &entries,
            &peer,
            Refresh::Unverified(served),
            later,
            offline_after,
        );
        let (_, listing) = entries.lock().unwrap()[&key(&peer)]
            .serving()
            .expect("listed");
        assert_eq!(listing.models, ["qwen", "glm"]);
        assert_eq!(listing.configured_contexts.get("glm"), Some(&8192));
        assert_eq!(
            listing.unverified,
            ["mimo"],
            "refused: only what calls no tools, here or in the verified listing"
        );

        // Re-pulled on new weights, whose lookup has not completed: the old
        // refusal no longer holds.
        let moved = Served {
            models: BTreeMap::from([
                ("qwen".to_string(), model(Some(true))),
                ("mimo".to_string(), model(None)),
                (
                    "rerank".to_string(),
                    ServedModel {
                        digest: Some("new-weights".into()),
                        ..model(None)
                    },
                ),
            ]),
            tags_answered: true,
        };
        store(
            &entries,
            &peer,
            Refresh::Unverified(moved),
            later + Duration::from_millis(10),
            offline_after,
        );
        let (_, listing) = entries.lock().unwrap()[&key(&peer)]
            .serving()
            .expect("listed");
        assert_eq!(listing.unverified, ["mimo", "rerank"]);
    }

    #[test]
    fn answers_apply_in_the_order_they_were_asked() {
        let entries = Mutex::new(HashMap::new());
        let peer = source(ProviderId::Mesh, "http://127.0.0.1:9/v1");
        let offline_after = Duration::from_secs(60);
        let served = |ids: &[&str]| Served {
            models: ids
                .iter()
                .map(|id| {
                    let model = ServedModel {
                        digest: None,
                        tools: None,
                        quantization: None,
                        context: None,
                        vision: None,
                        size: None,
                        no_information: false,
                    };
                    ((*id).to_string(), model)
                })
                .collect(),
            tags_answered: true,
        };
        let listing = |ids: &[&str]| Listing {
            models: ids.iter().map(|id| (*id).to_string()).collect(),
            ..Listing::default()
        };
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        // (what lands, when it was asked, what routes, refresh failed, step)
        let steps = [
            (
                Refresh::Listed(listing(&["a", "b"])),
                10,
                &["a", "b"][..],
                false,
                "verified",
            ),
            (
                Refresh::Unverified(served(&["a"])),
                5,
                &["a", "b"],
                false,
                "older: ignored",
            ),
            (
                Refresh::Unverified(served(&["a", "c"])),
                30,
                &["a"],
                true,
                "newer: filters",
            ),
            (
                Refresh::Listed(listing(&["a", "c"])),
                20,
                &["a", "c"],
                true,
                "newer listing",
            ),
            (
                Refresh::Listed(listing(&["b"])),
                15,
                &["a", "c"],
                true,
                "older listing",
            ),
            (
                Refresh::Listed(listing(&["a"])),
                40,
                &["a"],
                false,
                "newest listing",
            ),
            (Refresh::Unreachable, 60, &["a"], true, "newer silence"),
            (
                Refresh::Listed(listing(&["a", "d"])),
                50,
                &["a", "d"],
                false,
                "an answer landing after it",
            ),
            (
                Refresh::Unreachable,
                45,
                &["a", "d"],
                false,
                "older silence",
            ),
        ];
        for (refresh, asked, expected, refresh_failed, step) in steps {
            let silence = matches!(refresh, Refresh::Unreachable);
            let landed = Instant::now();
            store(&entries, &peer, refresh, at(asked), offline_after);
            let entry = &entries.lock().unwrap()[&key(&peer)];
            let (_, listing) = entry.serving().expect("listed");
            assert_eq!(listing.models, expected, "{step}");
            assert_eq!(
                entry.refresh_failed, refresh_failed,
                "{step}: refresh failed"
            );
            assert!(
                entry.last_answered.is_some_and(|at| at >= landed) != silence,
                "{step}: an answer shows the endpoint answered as it lands"
            );
        }
    }

    #[tokio::test]
    async fn a_model_on_new_weights_routes_once_its_own_lookup_shows_tools() {
        // While another model keeps every refresh unverified, a model re-pulled
        // onto new weights is asked again. On weights that call tools it routes
        // on, with its alias on the same weights and without the old weights'
        // quantization; while its own lookup runs late it is unknown and
        // routes on; once its lookup shows no tools it and its alias stop,
        // even with no digest to compare.
        let tags = [
            ("qwen3.8:27b-nvfp4", "qwen"),
            ("qwen3.8:latest", "qwen"),
            ("mimo-v2.6:9b-nvfp4", "mimo"),
        ];
        let first = stub_endpoint_on(
            "127.0.0.1:0",
            &OLLAMA_MODELS,
            Some(&OLLAMA_CAPABILITIES),
            &[("qwen3.8:27b-nvfp4", "Q4_K_M")],
            &[],
            &[],
            Some(&tags),
        )
        .await;
        let address = first.address();
        let sources = [source(ProviderId::Mesh, &first.base_url)];
        let short = Budget {
            request: Duration::from_millis(300),
            refresh: Duration::from_millis(600),
        };
        let discovery = cache(Duration::ZERO).with_budgets(INLINE, short);
        let up = discovery.discovered(&sources).await;
        assert!(up[0].models.iter().any(|id| id == "qwen3.8:latest"));
        let (listing, _) = discovery.usable(&sources[0]).expect("listed");
        assert!(listing.served_quants.contains_key("qwen3.8:27b-nvfp4"));
        first.stop();

        let mut models = OLLAMA_MODELS.to_vec();
        models.push("qwen3.9:32b");
        let mut tools = OLLAMA_CAPABILITIES.to_vec();
        tools.push(("qwen3.9:32b", &["completion", "tools"]));
        let no_tools: Vec<(&str, &[&str])> = tools
            .iter()
            .map(|(id, caps)| {
                if *id == "qwen3.8:27b-nvfp4" {
                    (*id, &["completion"][..])
                } else {
                    (*id, *caps)
                }
            })
            .collect();
        let repulled = [
            ("qwen3.8:27b-nvfp4", "qwen2"),
            ("qwen3.8:latest", "qwen2"),
            ("mimo-v2.6:9b-nvfp4", "mimo"),
        ];
        let late = [
            ("qwen3.8:27b-nvfp4", "qwen4"),
            ("qwen3.8:latest", "qwen4"),
            ("mimo-v2.6:9b-nvfp4", "mimo"),
        ];
        let new_quant = [("qwen3.8:27b-nvfp4", "Q8_0")];
        let steps = [
            (
                Some(&repulled[..]),
                &tools,
                &["qwen3.9:32b"][..],
                true,
                Some("Q8_0"),
                "new weights that call tools",
            ),
            (
                Some(&late[..]),
                &tools,
                &["qwen3.9:32b", "qwen3.8:27b-nvfp4"][..],
                true,
                None,
                "new weights whose lookup runs late",
            ),
            (
                None,
                &no_tools,
                &["qwen3.9:32b"][..],
                false,
                None,
                "no tools, no digest to compare",
            ),
        ];
        for (step_tags, capabilities, unreachable, routes, quant, step) in steps {
            let stub = restub(
                &address,
                &models,
                capabilities,
                unreachable,
                step_tags,
                &new_quant,
            )
            .await;
            discovery.discovered(&sources).await;
            discovery.settle().await;
            let (listing, _) = discovery.usable(&sources[0]).expect("still listed");
            for id in ["qwen3.8:27b-nvfp4", "qwen3.8:latest"] {
                assert_eq!(
                    listing.models.iter().any(|model| model == id),
                    routes,
                    "{step}: {id}"
                );
            }
            if routes {
                assert_eq!(
                    listing
                        .served_quants
                        .get("qwen3.8:27b-nvfp4")
                        .map(String::as_str),
                    quant,
                    "{step}: the new weights' quantization, or none, not the old"
                );
            } else {
                assert!(
                    !listing.ollama_tags.contains_key("qwen3.8:27b-nvfp4"),
                    "{step}: a model without tools leaves the tag groups"
                );
            }
            stub.stop();
        }
    }

    #[tokio::test]
    async fn a_peer_is_reported_silent_only_past_the_offline_window() {
        let entries = Mutex::new(HashMap::new());
        let peer = source(ProviderId::Mesh, "http://127.0.0.1:9/v1");
        let offline_after = Duration::from_millis(200);
        let reported = |entries: &Mutex<HashMap<SourceKey, Entry>>| {
            entries.lock().unwrap()[&key(&peer)].reported_silent
        };

        store(
            &entries,
            &peer,
            Refresh::Unreachable,
            Instant::now(),
            offline_after,
        );
        assert!(
            !reported(&entries),
            "a first ask that misses its budget is not yet silence"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
        store(
            &entries,
            &peer,
            Refresh::Unreachable,
            Instant::now(),
            offline_after,
        );
        assert!(reported(&entries), "never answered within the window");

        store(
            &entries,
            &peer,
            Refresh::Listed(Listing::default()),
            Instant::now(),
            offline_after,
        );
        assert!(!reported(&entries), "it answers again");
        store(
            &entries,
            &peer,
            Refresh::Unreachable,
            Instant::now(),
            offline_after,
        );
        assert!(
            !reported(&entries),
            "one miss after an answer is not silence"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
        store(
            &entries,
            &peer,
            Refresh::Unreachable,
            Instant::now(),
            offline_after,
        );
        assert!(reported(&entries));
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
                        &[],
                        &[],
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

    /// A peer one of whose models never answers its lookup (the Studio's
    /// gateway while that model's backend is down): a daemon that starts then
    /// has no verified listing to fall back on, and must not hide the models
    /// the peer did prove.
    #[tokio::test]
    async fn a_fresh_daemon_routes_what_a_partial_answer_proved() {
        // Four silent models are listed first: every first probe hangs for the
        // whole request budget, which must not keep the rest from being asked.
        let silent = [
            "mimo-v2.6:9b-nvfp4",
            "hf.co/Org/Model_GGUF:Q4_K_M",
            "slow-a:1b",
            "slow-b:1b",
        ];
        let models = [
            &silent[..],
            &["qwen3.8:27b-nvfp4", "embeddinggemma-2:740m", "gone:1b"],
        ]
        .concat();
        let stub = stub_endpoint_on(
            "127.0.0.1:0",
            &models,
            Some(&OLLAMA_CAPABILITIES),
            &[],
            &[],
            &silent,
            Some(&[
                ("qwen3.8:27b-nvfp4", "qwen-weights"),
                ("qwen:latest", "qwen-weights"),
                ("gone:1b", "qwen-weights"),
                ("mimo-v2.6:9b-nvfp4", "mimo-weights"),
            ]),
        )
        .await;
        let sources = [source(ProviderId::Mesh, &stub.base_url)];
        let short = Budget {
            request: Duration::from_millis(300),
            refresh: Duration::from_millis(600),
        };
        let found = cache(Duration::ZERO)
            .with_budgets(short, short)
            .discovered(&sources)
            .await;

        assert_eq!(
            found[0].models,
            ["qwen3.8:27b-nvfp4"],
            "the proven model routes"
        );
        assert_eq!(
            found[0].unverified,
            [
                "hf.co/Org/Model_GGUF:Q4_K_M",
                "mimo-v2.6:9b-nvfp4",
                "qwen:latest",
                "slow-a:1b",
                "slow-b:1b"
            ],
            "the silent ones, and an alias known only by its weights, are neither routed nor refused"
        );
        assert!(found[0].reachable, "the peer answered");

        // A local endpoint keeps its rule: nothing until a verified listing.
        let local = [source(ProviderId::Ollama, &stub.base_url)];
        let discovery = cache(Duration::ZERO).with_budgets(short, short);
        let _ = discovery.discovered(&local).await;
        assert!(discovery.usable(&local[0]).is_none());
    }

    /// A peer whose first probes prove nothing (one lookup hangs, one model
    /// is not found) is neither taken to lack a capability endpoint, which
    /// would route every model it lists, nor served a listing of nothing,
    /// which would refuse every selection.
    #[tokio::test]
    async fn a_peer_whose_probes_prove_nothing_serves_nothing() {
        let stub = stub_endpoint_on(
            "127.0.0.1:0",
            &["mimo-v2.6:9b-nvfp4", "gone:1b"],
            Some(&OLLAMA_CAPABILITIES),
            &[],
            &[],
            &["mimo-v2.6:9b-nvfp4"],
            None,
        )
        .await;
        let sources = [source(ProviderId::Mesh, &stub.base_url)];
        let short = Budget {
            request: Duration::from_millis(300),
            refresh: Duration::from_millis(600),
        };
        let discovery = cache(Duration::ZERO).with_budgets(short, short);
        let found = discovery.discovered(&sources).await;

        assert!(
            found.iter().all(|source| source.models.is_empty()),
            "nothing routes: {found:?}"
        );
        assert!(discovery.usable(&sources[0]).is_none());
    }

    /// A stub on `address` once the previous one has let it go.
    async fn restub(
        address: &str,
        models: &[&str],
        capabilities: &[(&str, &[&str])],
        unreachable: &[&str],
        tags: Option<&[(&str, &str)]>,
        quants: &[(&str, &str)],
    ) -> StubEndpoint {
        for _ in 0..40 {
            if tokio::net::TcpListener::bind(address).await.is_ok() {
                return stub_endpoint_on(
                    address,
                    models,
                    Some(capabilities),
                    quants,
                    &[],
                    unreachable,
                    tags,
                )
                .await;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the stub address is never free again");
    }

    #[tokio::test]
    async fn a_model_the_peer_stops_listing_stops_routing_while_another_is_unverified() {
        // The Studio swapped its backend: it no longer lists one model, and a
        // new one's lookup does not complete, so every refresh is unverified.
        // The dropped model must not keep routing to a backend that is gone,
        // and must come back once it is listed again.
        let first = stub_endpoint(&OLLAMA_MODELS, Some(&OLLAMA_CAPABILITIES)).await;
        let address = first.address();
        let sources = [source(ProviderId::Mesh, &first.base_url)];
        let short = Budget {
            request: Duration::from_millis(300),
            refresh: Duration::from_millis(600),
        };
        let discovery = cache(Duration::ZERO).with_budgets(INLINE, short);
        let up = discovery.discovered(&sources).await;
        assert!(up[0].models.iter().any(|id| id == "qwen3.8:27b-nvfp4"));
        first.stop();

        let mut capabilities = OLLAMA_CAPABILITIES.to_vec();
        capabilities.push(("qwen3.9:32b", &["completion", "tools"]));
        let mut swapped: Vec<&str> = OLLAMA_MODELS
            .iter()
            .copied()
            .filter(|id| *id != "qwen3.8:27b-nvfp4")
            .collect();
        swapped.push("qwen3.9:32b");
        let stub = restub(
            &address,
            &swapped,
            &capabilities,
            &["qwen3.9:32b"],
            None,
            &[],
        )
        .await;
        discovery.discovered(&sources).await;
        discovery.settle().await;
        let (listing, reachable) = discovery.usable(&sources[0]).expect("still listed");
        let without: Vec<String> = up[0]
            .models
            .iter()
            .filter(|id| *id != "qwen3.8:27b-nvfp4")
            .cloned()
            .collect();
        assert_eq!(listing.models, without, "the unlisted model stops routing");
        assert!(reachable, "the peer still answers");
        stub.stop();

        let mut restored = OLLAMA_MODELS.to_vec();
        restored.push("qwen3.9:32b");
        let _stub = restub(
            &address,
            &restored,
            &capabilities,
            &["qwen3.9:32b"],
            None,
            &[],
        )
        .await;
        discovery.discovered(&sources).await;
        discovery.settle().await;
        let (listing, _) = discovery.usable(&sources[0]).expect("still listed");
        assert_eq!(
            listing.models, up[0].models,
            "listed again, it routes again while the other lookup still runs late"
        );
    }

    #[tokio::test]
    async fn an_alias_routes_while_unverified_while_its_weights_call_tools() {
        // `/v1/models` leaves out an alias that `/api/tags` reports with a
        // listed model's weights, and it routes from a verified listing. While
        // a new model's lookup keeps every refresh unverified, the alias stays
        // while the peer still tags it, and while `/api/tags` does not answer;
        // re-pointed at weights that do not call tools, it stops routing.
        let tags = [
            ("qwen3.8:27b-nvfp4", "qwen"),
            ("qwen3.8:latest", "qwen"),
            ("mimo-v2.6:9b-nvfp4", "mimo"),
            ("embeddinggemma-2:740m", "gemma"),
        ];
        let first = stub_endpoint_on(
            "127.0.0.1:0",
            &OLLAMA_MODELS,
            Some(&OLLAMA_CAPABILITIES),
            &[],
            &[],
            &[],
            Some(&tags),
        )
        .await;
        let address = first.address();
        let sources = [source(ProviderId::Mesh, &first.base_url)];
        let short = Budget {
            request: Duration::from_millis(300),
            refresh: Duration::from_millis(600),
        };
        let discovery = cache(Duration::ZERO).with_budgets(INLINE, short);
        let up = discovery.discovered(&sources).await;
        assert!(up[0].models.iter().any(|id| id == "qwen3.8:latest"));
        first.stop();

        let mut models = OLLAMA_MODELS.to_vec();
        models.push("qwen3.9:32b");
        let mut capabilities = OLLAMA_CAPABILITIES.to_vec();
        capabilities.push(("qwen3.9:32b", &["completion", "tools"]));
        let repointed = [
            ("qwen3.8:27b-nvfp4", "qwen"),
            ("qwen3.8:latest", "gemma"),
            ("mimo-v2.6:9b-nvfp4", "mimo"),
            ("embeddinggemma-2:740m", "gemma"),
        ];
        let steps = [
            (Some(&tags[..]), true, "still tagged"),
            (None, true, "tags unknown"),
            (
                Some(&repointed[..]),
                false,
                "re-pointed at weights without tools",
            ),
        ];
        for (step_tags, routes, step) in steps {
            let stub = restub(
                &address,
                &models,
                &capabilities,
                &["qwen3.9:32b"],
                step_tags,
                &[],
            )
            .await;
            discovery.discovered(&sources).await;
            discovery.settle().await;
            let (listing, _) = discovery.usable(&sources[0]).expect("still listed");
            assert_eq!(
                listing.models.iter().any(|id| id == "qwen3.8:latest"),
                routes,
                "{step}"
            );
            stub.stop();
        }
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
